# Write BEAM-callable Rust functions

Declare `#[bif]` or `#[bif(typed)]` functions in a linked application crate and
call them from Erlang, Elixir, or Gleam with an ordinary module, function, and
arity. Start with [Call Rust from BEAM code](calling-rust-from-beam.md) for the
project layout and `dream.toml` wiring. The
[native function reference](../reference/rust-sdk/native-functions.md) covers
every callback signature, error variant, reduction rule, and supported Rustler
callback.

## Choose between `#[bif(typed)]` and untyped `#[bif]`

### Typed BIFs (`#[bif(typed)]`)

Use `#[bif(typed)]` when your function has fixed Rust parameter and return
types. DREAM infers the BEAM arity from the parameter list, decodes arguments
directly, and encodes the return value onto the caller's heap:

```rust,ignore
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
    Ok(cents - (cents * u64::from(percent)) / 100)
}
```

Returning `Result<T, DomainErr>` encodes as `{ok, Value}` or `{error, Reason}`
in BEAM; returning `Result<T, BifErr>` raises the BEAM exception (`badarg`,
`badarith`, `system_limit`, and so on) directly.

For bounded CPU-heavy or blocking I/O work that must leave the normal scheduler
thread, add `schedule = "dirty_cpu"` or `schedule = "dirty_io"` on a typed BIF:

```rust,ignore
#[bif(module = "pricing_native", typed, schedule = "dirty_cpu")]
pub fn hash_batch(payload: Bytes) -> Bytes {
    // Runs on the off-scheduler dirty CPU pool; owned arguments only.
    payload
}
```

Dirty typed BIFs stage owned inputs off the scheduler thread and park only the
calling BEAM process until completion. Borrowed `&str`, `&[u8]`, `&mut BifCtx`,
and `&mut BifEnv` parameters are rejected at compile time on dirty schedules;
use owned types such as `String`, `Bytes`, or `Vec<u8>` instead.

### Untyped BIFs (`#[bif]`)

Use untyped `#[bif(module = "...", arity = N)]` when you need polymorphic term
inspection (`BifVal`) or direct access to the VM environment (`&mut BifEnv`):

```rust,ignore
use dreamvm::bif::{BifCtx, BifErr, BifRet, BifVal, bif};

#[bif(module = "pricing_native", arity = 1)]
fn clamp_non_negative<'call>(
    ctx: &mut BifCtx<'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(n) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::ok(ctx.encode_small(n.max(0)))
}
```

Untyped `#[bif]` functions always execute on normal scheduler threads (the
macro rejects `schedule = "..."` without `typed`) and must stay bounded. Use a
native [process home](process-homes.md) when Rust needs to own state across
calls, wait for messages, call back into BEAM code, or run async tasks.

Note that `#[bif(capability = "...")]` records introspection metadata (for
`dreamvm mcp` and surface catalogs) and does **not** block calls on an ordinary
`Vm`; runtime BIF restriction uses `SandboxSurface` and the per-VM BIF
visibility mask inside [`ScriptSandbox`](script-sandbox.md) and
`SandboxedIsolate`.

## Supply callbacks to an OTP behaviour

An OTP process can keep its event loop and BEAM state while calling Rust
functions for its behaviour callbacks. The
[native event handler example](../../examples/native-event-handler/) supplies
`gen_event` callbacks with `#[bif]` declarations. After linking that
application, BEAM callers use the ordinary OTP interface:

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
results above contain its PID. The retained state lives in the BEAM heap, and
each Rust callback borrows its arguments only for the call.

The example also raises `error:badarg` from an event callback. OTP removes that
handler, invokes its `terminate/2` callback with the caught failure and
original state, and keeps the manager alive.

Linked public callbacks are visible to `erlang:function_exported/3`, including
the optional termination hook. Registration alone does not supply a complete
loaded BEAM module with `module_info/0,1` or `code:ensure_loaded/1` discovery
unless you list the module under `[rust] companion_modules` in `dream.toml` or
load a companion `.beam` module.

## Keep shared Rustler NIF source

If the same Rust crate must also run on standard Erlang/OTP, see
[Migrating Rustler NIFs](migrating-nifs.md) and the
[Rustler NIF oracle](../../acceptance/rustler_oracle/), which compiles one Rustler
0.37.4 crate for stock OTP and an assembled DREAM executable via `dream.toml`
and verifies both against the same probe suite. See
[Rust boundary evidence](../reference/rust-sdk/acceptance.md#rust-boundary-evidence)
and the [comparison workflow](../reference/rust-sdk/native-functions.md#current-examples-and-evidence)
for verification commands.
