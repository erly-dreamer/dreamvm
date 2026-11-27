# Call Rust from BEAM code

Link a Rust crate into your application and declare `#[bif(typed)]` or `#[bif]`
functions to call Rust directly from Erlang, Elixir, or Gleam using an ordinary
module, function, and arity.

## Write a typed native function (`#[bif(typed)]`)

Start with `#[bif(typed)]` whenever your function has fixed Rust parameter and
return types. DREAM infers the BEAM arity from the parameter list, decodes
arguments directly, and encodes the return value onto the caller's heap:

```rust
use dreamvm::bif::bif;
use dreamvm::prelude::*;

#[derive(Encode, Decode)]
pub enum DiscountError {
    InvalidPercent,
}

#[bif(module = "pricing_native", typed)]
pub fn apply_discount(cents: u64, percent: u8) -> Result<u64, DiscountError> {
    if percent > 100 {
        return Err(DiscountError::InvalidPercent);
    }
    let discount = ((u128::from(cents) * u128::from(percent)) / 100) as u64;
    Ok(cents - discount)
}
# fn main() {}
```

Returning `Result<T, DomainErr>` encodes as `{ok, Value}` or `{error, Reason}`
in BEAM; returning `Result<T, BifErr>` raises the BEAM exception (`badarg`,
`badarith`, `system_limit`, and so on) directly.

Wire the Rust crate into `dreamvm.toml` and list pure-Rust `#[bif]` modules
under `[rust] companion_modules` so DREAM synthesizes discoverable `.beam`
stubs for `code:which/1`, `erlang:function_exported/3`, Mix, Gleam, and rebar3:

```toml
[project]
name = "my_app"
runtime = "otp"
beam = { kind = "rebar3" }

[rust]
manifest = "native/Cargo.toml"
companion_modules = ["pricing_native"]
```

When `[rust] manifest` is omitted, `dreamvm build`, `dreamvm dev`, and
`dreamvm run` auto-discover `native/Cargo.toml`, `native/service/Cargo.toml`,
or a root `Cargo.toml` and link workspace crates that depend on `dreamvm`,
`dreamvm-liveview`, or `rustler`. Once linked, BEAM code calls
`pricing_native:apply_discount(1000, 15)` like any Erlang function.

## Offload CPU-heavy or blocking work (`schedule = "dirty_cpu" | "dirty_io"`)

Normal `#[bif]` functions run on the calling process's scheduler thread and
should stay sub-millisecond. For bounded CPU-heavy or blocking I/O work that
must leave the normal scheduler thread, add `schedule = "dirty_cpu"` or
`schedule = "dirty_io"` to a typed BIF:

```rust
use dreamvm::bif::bif;
use dreamvm::prelude::Bytes;

#[bif(module = "pricing_native", typed, schedule = "dirty_cpu")]
pub fn hash_batch(payload: Bytes) -> u64 {
    // Runs on the off-scheduler dirty CPU pool; owned arguments only.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in payload.as_ref() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
# fn main() {}
```

Dirty typed BIFs stage owned inputs off the scheduler thread and park only the
calling BEAM process until completion. Borrowed `&str`, `&[u8]`, `&mut BifCtx`,
and `&mut BifEnv` parameters are rejected at compile time on dirty schedules;
use owned types such as `String`, `Bytes`, or `Vec<u8>` instead.

## Write an untyped `#[bif]` for polymorphic terms

Use untyped `#[bif(module = "...", arity = N)]` when you need polymorphic term
inspection (`BifVal`) or direct access to the VM environment (`&mut BifEnv`):

```rust
use dreamvm::bif::{BifCtx, BifErr, BifRet, BifVal, bif};

#[bif(module = "pricing_native", arity = 1)]
fn clamp_non_negative<'call>(
    _ctx: &mut BifCtx<'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(n) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(BifVal::small(n.max(0)))
}
# fn main() {}
```

Untyped `#[bif]` functions always run on normal scheduler threads (the macro
rejects `schedule = "..."` without `typed`) and must stay bounded.

`#[bif(capability = "...")]` records introspection metadata (for `dreamvm mcp`
and surface catalogs) and does not block calls on an ordinary `Vm`. Runtime BIF
restriction uses `SandboxSurface` and the per-VM BIF visibility mask inside
[`ScriptSandbox`](script-sandbox.md) and `VmIsolate`.

## Supply callbacks to an OTP behaviour

An OTP process can keep its event loop and state as BEAM terms while calling
Rust `#[bif]` functions for its behaviour callbacks, such as `gen_event`.
Export the callbacks from a linked Rust module (and list the module under
`[rust] companion_modules` in `dreamvm.toml` so OTP discovers it):

```rust
use dreamvm::bif::bif;
use dreamvm::prelude::*;

#[bif(module = "native_event_handler", typed)]
pub fn init(initial: i64) -> (Atom, i64) {
    (atom("ok"), initial)
}

#[bif(module = "native_event_handler", typed)]
pub fn handle_event(event: Atom, count: i64) -> (Atom, i64) {
    let next = if event == atom("increment") { count + 1 } else { count };
    (atom("ok"), next)
}

#[bif(module = "native_event_handler", typed)]
pub fn handle_call(_req: Atom, count: i64) -> (Atom, i64, i64) {
    (atom("ok"), count, count)
}

#[bif(module = "native_event_handler", typed)]
pub fn terminate(_reason: OwnedTerm, count: i64) -> i64 {
    count
}
# fn main() {}
```

Once linked, Erlang callers drive the handler through the ordinary `gen_event`
API:

```erlang
{ok, Manager} = gen_event:start(),
ok = gen_event:add_handler(Manager, native_event_handler, 0),
ok = gen_event:sync_notify(Manager, increment),
1 = gen_event:call(Manager, native_event_handler, inspect),
1 = gen_event:delete_handler(Manager, native_event_handler, normal),
ok = gen_event:stop(Manager).
```

Here `gen_event` owns the counter as a BEAM term and passes it into each Rust
callback, which returns ordinary callback tuples such as `{ok, NewState}`.
The callbacks run inside the event-manager process, so `self()` is the manager
pid and retained state lives on the BEAM heap. If a callback raises
`error:badarg`, OTP removes that handler, calls `terminate/2` with the caught
failure and previous state, and keeps the manager alive. List the callback
module under `[rust] companion_modules` in `dreamvm.toml` when callers expect
`module_info/0,1` or `code:ensure_loaded/1` discovery.

## Move a hot BEAM path to Rust

Measure the full application path on a release build before rewriting a BEAM
function. [Performance and scheduling](performance.md) explains how to benchmark
the full boundary (codec, scheduling, and delivery) rather than timing only a
Rust function body.

When a profiled pure-BEAM calculation is a bottleneck, replace it in place with
a `#[bif(typed)]` function that preserves the exact module, function name,
arity, return shapes, and exceptions:

1. **Keep the original BEAM implementation as an oracle.** Capture inputs
   covering empty collections, integer boundaries, invalid bytes, exceptions,
   and output order on the pinned OTP release.
2. **Choose the right execution shape.** Put short bounded calculations in a
   normal `#[bif(typed)]` or `#[bif]`, bounded CPU or blocking I/O helpers in
   `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`, and stateful or
   waiting workers in a native [process home](process-homes.md).
3. **Compare outputs against pinned OTP.** Run both implementations on the same
   inputs and verify identical encoded results and errors; see
   [Test from BEAM](testing-from-beam.md) and
   [Test from Rust](testing-from-rust.md).
4. **Re-measure at the application boundary.** Repeat your original release
   benchmark with term encoding, decoding, and scheduling included before
   keeping the native path.

You can also verify cross-module `-spec` and `-behaviour` contracts across
compiled BEAM modules and stamp verified bytecode with:

```console
$ dreamvm check --specs --stamp
```

## Choose a function or a Rust process

Use a `#[bif]` function for a short operation with a direct return value. Use a
Rust process when Rust should own the receive loop and service state, wait for
another process, or run asynchronous or blocking work. A Rust service
registered with `dreamvm::register_service!` starts from Erlang with
`dreamvm_native:spawn_link(Type, Args)` or
`dreamvm_native:spawn_link(Type, Args, RegisteredName)` (and in Elixir with
`DreamVM.Native.spawn_link/2,3`), returning `{ok, Pid}` or `{error, Reason}`.
See [Use Erlang and Rust](erlang-with-rust.md) and
[Use Elixir and Rust](elixir-with-rust.md).

## Keep supported Rustler source

When the same native crate must also build and run on standard Erlang/OTP, use
DREAM's Rustler 0.37.4 compatibility shim. When `dreamvm build`, `dreamvm dev`,
or `dreamvm run` discovers a Rust workspace crate depending on `rustler`, it
automatically patches in DREAM's safe-Rust Rustler compatibility shim. Keep the
ordinary BEAM wrapper: its `erlang:load_nif/2` call activates linked callbacks
for that exact module version, while an uninitialized call runs the wrapper's
fallback (commonly `error:nif_not_loaded`).

See [Migrating Rustler NIFs](migrating-nifs.md), the
[Rust BIFs and Rustler NIFs example](../../examples/07-rust-bifs-and-rustler-nifs/README.md),
and the [native functions SDK reference](../reference/rust-sdk/native-functions.md).
