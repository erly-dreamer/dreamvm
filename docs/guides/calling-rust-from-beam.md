# Call Rust from BEAM code

Link a Rust crate into your application and declare `#[bif(typed)]` or `#[bif]`
functions to call Rust directly from Erlang, Elixir, or Gleam using an ordinary
module, function, and arity.

## Choose the right native function shape

Pick the execution shape that matches how your Rust code interacts with the
calling BEAM process and the VM scheduler:

| Shape | Declaration | Runs on | Choose it when |
| --- | --- | --- | --- |
| **Lexical `#[bif(typed)]`** | `#[bif(module = "...", typed)] fn ...` | Calling scheduler thread | Fast, sub-millisecond synchronous Rust with zero suspension, borrowed `&str` / `&[u8]` inputs, and no BEAM callbacks |
| **Dirty `#[bif(typed)]`** | `#[bif(module = "...", typed, schedule = "dirty_cpu" \| "dirty_io")] fn ...` | Off-scheduler dirty worker pool | Bounded CPU-heavy or blocking I/O work with owned arguments that does not need to call back into BEAM |
| **Same-pid reentrant `#[bif(typed)]`** | `async fn` (`schedule = "async"`), `schedule = "fiber"`, or `schedule = "thread"` | Calling process's own `Pid` (scheduler shard, coroutine stack, or bounded OS thread) | Rust needs to call back into BEAM (`apply`, `call_fun`, `#[import(process)]`), run `$gen_call`, sleep, read or write the process dictionary, or allocate `Pid`-owned resources |

When Rust should own a long-lived mailbox receive loop, persistent service
state, or supervision lifecycle, use a native Rust process (`TypedGenServer` or
`ProcessSpec`) instead; see [Choose a function or a Rust process](#choose-a-function-or-a-rust-process).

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

Dirty typed BIFs stage owned inputs off the scheduler thread. A real-time VM
parks only the calling BEAM process until the job completes; in a bare
native-function environment or a stepped deterministic-simulation VM the job
runs inline and the caller joins it synchronously. Borrowed `&str`, `&[u8]`,
`&mut BifCtx`, and `&mut BifEnv` parameters are rejected at compile time on
dirty schedules; use owned types such as `String`, `Bytes`, or `Vec<u8>`
instead.

## Call back into BEAM on the caller's `Pid` (reentrant `#[bif(typed)]`)

Sometimes a BEAM process calls a Rust function that needs to call back into
Erlang or Elixir, make a `$gen_call` to a `gen_server`, sleep without stalling
the scheduler, read or write the process dictionary, or allocate a resource
tied to the calling process's lifetime. Same-pid reentrant `#[bif(typed)]`
functions let Rust suspend and re-enter BEAM while keeping the calling process's
exact identity.

### How Rust and BEAM semantics fit together

- **Same `Pid`, untouched mailbox:** for BEAM developers, calling a reentrant
  BIF behaves like calling another module function on the same process. `self()`
  stays identical across every `BEAM -> Rust -> BEAM` hop, process dictionary
  keys are shared with the caller, and unread messages plus the active
  `receive` scan position stay untouched. Reentrant contexts intentionally omit
  `recv()`, `try_recv()`, and `node()` so mailbox demand stays owned by BEAM.
- **Exceptions unwind Rust `Drop` guards cleanly:** for Rust developers, when a
  nested BEAM call raises an `error`, `exit`, or `throw`, `cx.apply(...)`
  returns `Err(BifCallError::Raised(Box<BeamRaised>))`. Propagating it with `?`
  runs every local Rust `Drop` guard as the Rust frame unwinds, and DREAM then
  re-raises the original `(class, reason, stacktrace)` verbatim into the outer
  BEAM caller.
- **Owned arguments:** every value parameter after the leading context must be
  an owned `Send + 'static` `Decode` type (such as `String`, `Bytes`, `Pid`, or
  primitive integers). The BEAM arity is inferred from those value parameters,
  excluding `cx`.

### Async reentrant BIFs (`async fn` / `BifAsyncCtx`)

Start with `async fn` and `cx: &mut BifAsyncCtx<'_>` (omitting `schedule` or
setting `schedule = "async"`). The future polls on the calling process's
scheduler shard and uses the shard's timer wheel for `cx.sleep`, so pure BEAM
callbacks and sleeps require no Tokio runtime.

Here is the smallest complete `BEAM -> Rust -> BEAM` round-trip. An Erlang
module exports `pricing_rules:normalize/1` and calls a Rust BIF that invokes
it back on the same `Pid`:

```erlang
-module(pricing_rules).
-export([normalize/1, demo/0]).

normalize(Cents) when is_integer(Cents), Cents >= 0 ->
    (Cents div 100) * 100.

demo() ->
    %% Calls into Rust, which calls pricing_rules:normalize/1 on self().
    pricing_native:normalized_quote(1050).
```

```rust
use dreamvm::bif::{BifAsyncCtx, BifCallError, bif};

#[bif(module = "pricing_native", typed)]
pub async fn normalized_quote(
    cx: &mut BifAsyncCtx<'_>,
    cents: u64,
) -> Result<u64, BifCallError> {
    let base: u64 = cx.apply("pricing_rules", "normalize", &[cents]).await?;
    Ok(base.saturating_add(50))
}
# fn main() {}
```

When a reentrant BIF also needs to query an OTP `gen_server` via `$gen_call`,
update the caller's process dictionary, sleep, send an audit message, or
allocate a `Pid`-owned resource, the same `BifAsyncCtx<'_>` handles all of
them. On the Erlang side, a `gen_server` matches the `#[term(tuple)]` request
shape `{tax_lookup, RegionBin, Cents}`:

```erlang
handle_call({tax_lookup, <<"US">>, Cents}, _From, State) ->
    {reply, Cents div 10, State};
handle_call({tax_lookup, _Region, Cents}, _From, State) ->
    {reply, Cents div 5, State}.
```

And the Rust BIF coordinates the BEAM callback, `$gen_call`, process
dictionary, sleep, send, and resource allocation on the caller's `Pid`:

```rust
use std::time::Duration;
use dreamvm::bif::{BifAsyncCtx, BifCallError, BifErr, bif};
use dreamvm::prelude::*;
use dreamvm::resources::{OnOwnerDown, Resource, resource};

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
pub struct TaxLookup {
    pub region: String,
    pub cents: u64,
}

#[resource(name = "quote_receipt")]
pub struct QuoteReceipt {
    pub total_cents: u64,
}

impl OnOwnerDown for QuoteReceipt {
    fn on_owner_down(&self, _owner: Pid) {}
}

#[bif(module = "pricing_native", typed)]
pub async fn quote_async(
    cx: &mut BifAsyncCtx<'_>,
    tax_server: Pid,
    audit_pid: Pid,
    region: String,
    cents: u64,
) -> Result<(u64, Resource<QuoteReceipt>), BifCallError> {
    let base: u64 = cx.apply("pricing_rules", "normalize", &[cents]).await?;
    let tax = cx
        .call(
            tax_server,
            TaxLookup { region, cents: base },
            Duration::from_secs(2),
        )
        .await?;
    let total = base.saturating_add(tax);

    let _prev: Option<u64> = cx.pdict_put(atom("last_quote"), total).await?;
    let cached: Option<u64> = cx.pdict_get(atom("last_quote")).await?;
    cx.sleep(Duration::from_millis(5)).await?;
    cx.send(audit_pid, (atom("quoted"), cx.pid(), cached.unwrap_or(total)))?;

    let receipt = Resource::new_owned(
        QuoteReceipt { total_cents: total },
        cx.resource_owner(),
    )
    .map_err(|_| BifErr::SystemLimit)?;
    Ok((total, receipt))
}
# fn main() {}
```

Notice two details in `quote_async`:

- `cx.send(...)` is synchronous (no `.await`), preserving FIFO message order
  with the process's other sends.
- `Resource::new_owned(..., cx.resource_owner())` binds `QuoteReceipt` to the
  calling BEAM `Pid`, so `on_owner_down` runs when that process exits rather
  than when `quote_async` returns.

### Fiber and thread reentrant BIFs (`BifFiberCtx` and `BifThreadCtx`)

When sequential code reads more clearly without `async` / `.await`, use
`schedule = "fiber"` with `cx: &mut BifFiberCtx<'_>` (requires the `fiber`
Cargo feature, included in `full`). When blocking synchronous Rust or C FFI
libraries also need to call back into BEAM on the caller's `Pid`, use
`schedule = "thread"` with `cx: &mut BifThreadCtx<'_>`:

```rust
use std::time::Duration;
use dreamvm::bif::{BifCallError, BifFiberCtx, BifThreadCtx, bif};
use dreamvm::prelude::*;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
pub struct TaxLookup {
    pub region: String,
    pub cents: u64,
}

#[bif(module = "pricing_native", typed, schedule = "fiber")]
pub fn quote_fiber(
    cx: &mut BifFiberCtx<'_>,
    tax_server: Pid,
    region: String,
    cents: u64,
) -> Result<u64, BifCallError> {
    let base: u64 = cx.apply("pricing_rules", "normalize", &[cents])?;
    let tax = cx.call(
        tax_server,
        TaxLookup { region, cents: base },
        Duration::from_secs(2),
    )?;
    let _prev: Option<u64> = cx.pdict_put(atom("last_quote"), base.saturating_add(tax))?;
    cx.sleep(Duration::from_millis(5))?;
    Ok(base.saturating_add(tax))
}

#[bif(module = "pricing_native", typed, schedule = "thread")]
pub fn quote_thread(
    cx: &mut BifThreadCtx<'_>,
    tax_server: Pid,
    audit_pid: Pid,
    region: String,
    cents: u64,
) -> Result<u64, BifCallError> {
    if cx.is_cancelled() {
        return Err(BifCallError::Cancelled);
    }
    // Blocking Rust or C FFI work can run on this bounded OS worker thread
    // before calling back into BEAM on the caller's own Pid.
    let base: u64 = cx.apply("pricing_rules", "normalize", &[cents])?;
    let tax = cx.call(
        tax_server,
        TaxLookup { region, cents: base },
        Duration::from_secs(2),
    )?;
    let total = base.saturating_add(tax);
    cx.send(audit_pid, (atom("quoted"), cx.pid(), total))?;
    Ok(total)
}
# fn main() {}
```

`quote_fiber` yields cooperatively through `BifFiberCtx` methods on a
scheduler-pinned coroutine stack (avoid OS-blocking calls inside a fiber).
`quote_thread` runs on a dedicated OS worker thread from the VM's bounded
thread pool. Checking `cx.is_cancelled()` once before blocking work only avoids
starting work after the caller has exited or the VM has begun stopping; it
cannot interrupt a blocking Rust or C FFI call already underway, so
long-running loops should poll `cx.is_cancelled()` cooperatively between
chunks. See
[Native functions](../reference/rust-sdk/native-functions.md#same-pid-reentrant-typed-bifs)
for the complete attribute grammar, error lowering table, sandbox opt-in flags,
and admission limits.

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

`BifVal::as_small` in the example above accepts only immediate small integers;
a boxed bignum yields `None`, and the BIF reports `BadArg` for it.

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
   `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`, helpers that need
   same-pid BEAM callbacks or `$gen_call` in a reentrant `#[bif(typed)]`
   (`async fn`, `schedule = "fiber"`, or `schedule = "thread"`), and stateful
   mailbox workers in a native [process home](process-homes.md).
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

Use a lexical or dirty `#[bif]` function for a bounded operation with a direct
return value, or a reentrant `#[bif(typed)]` when the function needs to call
back into BEAM, run `$gen_call`, sleep, or update the caller's process
dictionary on the calling process's own `Pid`. Use a Rust process when Rust
should own the mailbox receive loop and service state, handle arbitrary
asynchronous deliveries, or manage an independent supervision lifecycle. A Rust
service registered with `dreamvm::register_service!` starts from Erlang with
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
