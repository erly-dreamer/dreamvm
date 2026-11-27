# Call Rust from BEAM code

Link a Rust crate into your application and declare `#[bif]` functions to call
it from Erlang, Elixir, or Gleam. A BIF is a runtime-provided BEAM function;
the caller uses an ordinary module, function, and arity. For example:

```rust
use dreamvm::bif::{BifCtx, BifRet, BifVal, bif};

#[bif(module = "native_math", arity = 1)]
fn identity<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}
# fn main() {}
```

Declare your project and Rust workspace in unified `dream.toml`:

```toml
[project]
name = "my_app"
runtime = "otp"
beam = { kind = "rebar3" }

[rust]
manifest = "native/Cargo.toml"
companion_modules = ["native_math"]
```

When `[rust] manifest` is omitted, `dreamvm build` auto-discovers
`native/Cargo.toml`, `native/service/Cargo.toml`, or a root `Cargo.toml` and
links workspace crates that depend on `dreamvm`, `dreamvm-liveview`, or
`rustler`. The assembled executable collects its linked registrations so BEAM
code can call `native_math:identity(Value)` and receive that same value.

The function runs inside the calling process: its arguments are valid only for
the call, and its result is written onto the caller's heap. Keep normal
callbacks bounded because they run on a scheduler thread, or offload bounded
heavy work with `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`. See
[Native functions](native-functions.md) for reading arguments, building results,
exceptions, scheduling, and NIF wrapper registration.

`#[bif(capability = "...")]` records introspection metadata (for `dreamvm mcp`
and surface catalogs) and does **not** block calls on an ordinary `Vm`; runtime
BIF restriction uses `SandboxSurface` and the per-VM BIF visibility mask inside
[`ScriptSandbox`](script-sandbox.md) and `SandboxedIsolate`.

## Move a hot BEAM path to Rust

Measure the full application path before rewriting a BEAM function. Record
throughput, tail latency, payload sizes, and error cases on a release build.
[Performance and scheduling](performance.md) explains how to benchmark the full
boundary (codec, scheduling, and delivery) rather than timing only a Rust
function body.

When a profiled pure-BEAM calculation is a real bottleneck, replace it in place
with a typed `#[bif(typed)]` function that preserves the exact module, function
name, arity, return shapes, and exceptions:

```rust
use dreamvm::bif::bif;
use dreamvm::prelude::*;

#[derive(Encode, Decode)]
pub enum FeeTier {
    Gold,
    Silver,
}

#[derive(Encode, Decode)]
pub enum RuleError {
    ZeroAmount,
}

#[bif(module = "order_rules", typed)]
pub fn service_fee(net: u64, tier: FeeTier) -> Result<u64, RuleError> {
    if net == 0 {
        return Err(RuleError::ZeroAmount);
    }
    match tier {
        FeeTier::Gold => Ok(net / 20),
        FeeTier::Silver => Ok(net / 10),
    }
}
# fn main() {}
```

Follow a four-step migration loop so callers never notice a behavioral change:

1. **Keep the original BEAM implementation as an oracle.** Capture inputs
   covering empty collections, integer boundaries, invalid bytes, exceptions,
   and output order on the pinned OTP release.
2. **Choose the right execution shape.** Put short bounded calculations in a
   normal `#[bif]` or `#[bif(typed)]`, bounded CPU or blocking I/O helpers in
   `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`, and stateful or
   waiting workers in a native [process home](process-homes.md).
3. **Compare outputs against pinned OTP.** Run both implementations on the same
   inputs and verify identical encoded results and errors; see
   [Test from BEAM](testing-from-beam.md) and
   [Test from Rust](testing-from-rust.md).
4. **Re-measure at the application boundary.** Repeat your original release
   benchmark with term encoding, decoding, and scheduling included before
   keeping the native path.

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
another process, or do asynchronous or blocking work. An OTP behaviour can
instead retain its state as BEAM terms and call Rust functions; see the
[event handler example](native-functions.md#supply-callbacks-to-an-otp-behaviour).
A Rust service registered with `dreamvm::register_service!` starts from BEAM
code with `dreamvm_native:spawn_link(Type, Arguments)` or
`dreamvm_native:spawn_link(Type, Arguments, Name)`, which returns `{ok, Pid}`; see
[Use Erlang and Rust](erlang-with-rust.md). Rust can call BEAM functions
through typed imports or eval; see
[Call BEAM code from Rust](calling-beam-from-rust.md).

## Keep supported Rustler source

When the same native source must also run on standard Erlang/OTP, use the
supported Rustler 0.37.4 shim. When `dreamvm build` or `dreamvm dev` discovers
a Rust workspace crate depending on `rustler`, it automatically patches in
DREAM's safe-Rust Rustler compatibility shim. Keep the ordinary BEAM wrapper:
its direct `erlang:load_nif/2` call activates linked callbacks for that exact
module version. Linking alone does not activate a NIF. An uninitialized local
call executes the wrapper's original fallback, commonly `error:nif_not_loaded`.
Normal and dirty CPU/I/O callbacks can use supported resources and codecs. See
[Migrating Rustler NIFs](migrating-nifs.md) and
[Native functions](native-functions.md) for the supported subset and load rules.

The [Rustler NIF oracle](../../acceptance/rustler_oracle/) builds the same Rustler
source for stock OTP and an assembled DREAM executable, verifying normal and
dirty calls, exceptions, resource identity, and custom tracers against pinned
OTP. See [Test from BEAM](testing-from-beam.md) for the oracle workflow.
