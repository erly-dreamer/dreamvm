# Write Rust functions that BEAM code can call

`#[bif]` and the Rustler shim let BEAM code call Rust functions linked into
the application executable. Each call runs inside the calling BEAM process and
returns a term or raises an exception there.

For a task-oriented introduction and the function-versus-process decision, read
[Call Rust from BEAM code](../../guides/calling-rust-from-beam.md). If you are
porting an existing NIF crate, see [Migrating NIFs](../../guides/migrating-nifs.md)
and the [Rust BIFs and Rustler NIFs example](../../../examples/07-rust-bifs-and-rustler-nifs/).

| Approach | Choose it when | Rust dependency |
| --- | --- | --- |
| Option 1: DREAM-native (`#[bif(typed)]`, `#[bif]`) | You own the Rust source and want DREAM's typed codec, scoped `BifEnv`, dirty pool schedules, or same-pid BEAM-reentrant callbacks | `dreamvm` |
| Option 2: Rustler compatibility (`#[rustler::nif]`) | An existing Rustler 0.37.4 crate must keep one shared source across standard Erlang/OTP and DREAM | `rustler`, wired to DREAM's shim during `dreamvm build` |

Assembled production executables produced by `dreamvm build` link native crates
statically and compile dynamic `dlopen` loading out; dynamic `cdylib`
hot-reload is enabled in `dreamvm dev` on the workstation CLI
(`cargo install --path crates/dreamvm-cli`).

## Option 1: Write a DREAM-native function

### Typed BIFs (`#[bif(typed)]`)

When a BIF has fixed argument and return types, add `typed` to `#[bif(...)]`.
DREAM infers the BEAM arity from the Rust parameter list (excluding an optional
leading `&mut BifCtx` or `&mut BifEnv`), decodes arguments directly via
`dreamvm::codec::raw::TurnDecoder` without interning dynamic atoms, and encodes
the return value onto the caller's heap:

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

A `Result<T, DomainErr>` where `DomainErr: Encode` encodes as `{ok, T}` or
`{error, DomainErr}`; returning `Result<T, BifErr>` raises the `BifErr`
exception in the caller instead.

For CPU-intensive or blocking I/O helpers that must leave the scheduler thread,
`#[bif(module = "...", typed, schedule = "dirty_cpu")]` and
`schedule = "dirty_io"` stage owned arguments onto a persistent off-scheduler
worker pool and park only the calling BEAM process until completion. Borrowed
`&[u8]` and `&str` parameters are rejected at compile time on dirty schedules;
take `Bytes`, `String`, or `Vec<u8>` instead.

### Same-pid reentrant typed BIFs

When a native function needs to call back into BEAM, perform `$gen_call`,
sleep, access the caller's process dictionary, or allocate `Pid`-owned
resources while staying on the calling BEAM process's own `Pid`, declare a
same-pid reentrant `#[bif(typed)]` function.

```rust
use dreamvm::bif::{BeamRaised, BifAsyncCtx, BifCallError, bif};
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;

#[beam_module("order_rules_beam")]
mod rules {
    #[import(process)]
    pub fn normalize(cents: u64) -> u64;
}

#[bif(module = "order_rules", typed, error_info = "order_rules_err")]
pub async fn apply_and_check(
    cx: &mut BifAsyncCtx<'_>,
    cents: u64,
    callback: OwnedTerm,
) -> Result<u64, BifCallError> {
    let base = rules::normalize(cx, cents).await?;
    let adjusted: u64 = match cx
        .apply_mfa_caught(&mfa!("order_rules_beam", "cap", 1), (base,))
        .await?
    {
        Ok(capped) => capped,
        Err(BeamRaised { .. }) => base,
    };
    let final_cents: u64 = cx.call_fun(&callback, (adjusted,)).await?;
    Ok(final_cents)
}
# fn main() {}
```

#### Attribute grammar and compile-time checks

A reentrant BIF selects one of three execution schedules, each paired with its
exact leading `&mut` context parameter:

| Declaration | Leading parameter (excluded from arity) | Execution model |
| --- | --- | --- |
| `#[bif(typed)] async fn ...` (or `schedule = "async"`) | `cx: &mut BifAsyncCtx<'_>` | Future polled on the caller's scheduler shard (no Tokio required for BEAM calls or `sleep`) |
| `#[bif(typed, schedule = "fiber")] fn ...` | `cx: &mut BifFiberCtx<'_>` | Scheduler-pinned stackful coroutine (`fiber` Cargo feature) |
| `#[bif(typed, schedule = "thread")] fn ...` | `cx: &mut BifThreadCtx<'_>` | Dedicated OS worker thread from the VM's bounded thread pool |

Supported optional attribute keys on reentrant `#[bif(typed)]` functions:

- `module = "..."` (string literal or const path; defaults to crate-root
  `bif_module!("...")`).
- `name = "..."` (defaults to the Rust function identifier).
- `arity = N` (optional; inferred from value parameters excluding `cx`, up to
  `255`; if supplied, must match the inferred value parameter count).
- `visibility = "public" | "private_nif"` (defaults to `"public"`).
- `error_info = "<module>"` (attaches a companion error-info module name to
  native `BifErr` raises on public exported BIFs (`visibility = "public"`);
  does not apply to `visibility = "private_nif"` stubs, and is rejected on
  non-reentrant BIFs).

Compile-time rejections enforced by `#[bif]`:

- Omitting `typed` on an `async fn` or with `schedule = "async" | "fiber" | "thread"`.
- Pairing `async fn` with any schedule other than omitted or `"async"`, or
  pairing a non-`async fn` with `schedule = "async"`.
- `unsafe fn`, variadic functions, or any non-Rust ABI (only default /
  `extern "Rust"` is accepted so panics can be caught instead of aborting).
- `self` receivers, generic type/lifetime/const parameters, `where` clauses, or
  `impl Trait` parameters.
- `capability = "..."` (use `SandboxPolicy::{allow_reentrant_bifs, allow_reentrant_thread_bifs}`
  for runtime admission) or `wants_process = false`.
- Missing, shared (`&Bif*Ctx<'_>`), or mismatched context parameter types (type
  aliases for the matching `&mut Bif*Ctx<'_>` are accepted).
- Borrowed or non-`Send` value arguments: every value parameter must implement
  `for<'de> Decode<'de> + Send + 'static` (borrowed `&str` and `&[u8]` fail at
  compile time; use `String`, `Bytes`, or `Vec<u8>`).

#### Branded contexts and method surface

All three context types live in `dreamvm::bif` (`BifFiberCtx` is gated on the
`fiber` feature). Each carries an invariant lifetime `'inv` so it cannot escape
its invocation scope or unify with `'static`:

- `BifAsyncCtx<'_>`: `Send + !Sync + !Clone + !Copy`
- `BifFiberCtx<'_>`: `!Send + !Sync + !Clone + !Copy`
- `BifThreadCtx<'_>`: `!Send + !Sync + !Clone + !Copy`

All three intentionally omit `recv()`, `try_recv()`, and `node()`: mailbox
demand remains owned by BEAM, and unread messages plus the caller's active
`receive` scan position stay untouched across reentrant calls.

Methods below return a `Future + Send + '_` (requiring `.await`) on
`BifAsyncCtx` and execute synchronously on `BifFiberCtx` and `BifThreadCtx`,
except `pid`, `is_cancelled`, `extension`, `resource_owner`, and `send`, which
are synchronous on all three contexts. Codec bounds follow standard SDK traits:
encoded inputs (`A`, `F`, `M`, `K`, `V`) implement `Encode`, decoded outputs
(`Resp`, `V`, `Prev`) implement `for<'de> Decode<'de>`, `$gen_call` requests
implement `Req: Request`, and heterogeneous argument tuples (`Args` on
`apply_mfa_caught`, `call_fun`, and `call_fun_caught`) accept `EvalArgs`
with tuples of up to 16 elements and slices, arrays, or vectors of up to 255.

| Method | Signature / behavior |
| --- | --- |
| `pid(&self) -> Pid` | Returns the calling BEAM process's canonical `Pid` (`self()` stays identical across nested calls) |
| `is_cancelled(&self) -> bool` | `true` once the calling process exited, discarded its call stack via `erlang:hibernate/3`, or the VM began stopping |
| `apply(&mut self, module: &str, function: &str, args: impl EvalArgs) -> Result<Resp, BifCallError>` | Calls `module:function(args)` on the caller's `Pid` (`Resp: for<'de> Decode<'de>`). Uncaught BEAM exceptions return `Err(BifCallError::Raised(Box<BeamRaised>))` |
| `apply_caught(&mut self, module: &str, function: &str, args: impl EvalArgs) -> Result<Result<Resp, BeamRaised>, BifCallError>` | Same-pid MFA call (`Resp: for<'de> Decode<'de>`) returning caught BEAM exceptions as `Ok(Err(BeamRaised))` |
| `apply_mfa(&mut self, target: impl Borrow<Mfa>, args: impl EvalArgs) -> Result<Resp, BifCallError>` | Calls a parsed MFA on the caller's PID after checking arity |
| `apply_mfa_caught(&mut self, target: impl Borrow<Mfa>, args: impl EvalArgs) -> Result<Result<Resp, BeamRaised>, BifCallError>` | Checks `args.arity() == target.arity` before encoding. Reply decode mismatches return `BifCallError::ResultDecode(Box<DecodeFailure>)` retaining the raw term and path |
| `#[import(process)]` wrappers | `BifAsyncCtx` works with `func(cx, ...).await`, `BifFiberCtx` with `func_fiber(cx, ...)`, and `BifThreadCtx` with `func_blocking(cx, ...)`. `?` converts default `ImportError` (`ImportError<Infallible>`) into `BifCallError`; wrappers declaring a custom domain error return `ImportError<E>` and must map `E` explicitly |
| `call_fun(&mut self, fun: &F, args: impl EvalArgs) -> Result<Resp, BifCallError>` | Invokes a BEAM `fun` (`F: Encode`, such as `OwnedTerm` or captured `Fun`) on the caller's `Pid` via same-pid `erlang:apply/2` with the supplied arguments |
| `call_fun_caught(&mut self, fun: &F, args: impl EvalArgs) -> Result<Result<Resp, BeamRaised>, BifCallError>` | Same-pid `erlang:apply/2` (`F: Encode`) returning caught BEAM exceptions as `Ok(Err(BeamRaised))` |
| `call(&mut self, dest: impl Into<ProcessDest>, req: Req, timeout: Duration) -> Result<Req::Reply, BifCallError>` | Drop-safe OTP `$gen_call` (`Req: Request`) using a reply alias and post-timeout drain without disturbing unread mailbox messages (requires `SandboxSurface::SupervisedActors`) |
| `send(&mut self, dest: impl Into<ProcessDest>, msg: M) -> Result<(), BifCallError>` | Synchronous on all three contexts (no `.await`, `M: Encode`); delivers in FIFO order with the process's other sends; sends to a dead `Pid` succeed silently (requires `SandboxSurface::SupervisedActors`) |
| `sleep(&mut self, duration: Duration) -> Result<(), BifCallError>` | Suspends on the scheduler shard's timer wheel (`BifAsyncCtx` / `BifFiberCtx`, virtual-clock deterministic under `ScriptSandbox`) or on a cancellable worker condvar (`BifThreadCtx`, returning `Err(BifCallError::Cancelled)` promptly on exit or stop) |
| `pdict_get<K, V>(&mut self, key: K) -> Result<Option<V>, BifCallError>` | Reads the caller's process dictionary (`K: Encode`, `V: for<'de> Decode<'de>`) with BEAM exact equality (`=:=`), distinguishing an absent key (`Ok(None)`) from an explicitly stored `undefined` atom (`Ok(Some(...))`); requires `SandboxSurface::SupervisedActors` (otherwise `Eval(EvalError::Undef)` for `erlang:get/1`) |
| `pdict_put<K, V, Prev>(&mut self, key: K, val: V) -> Result<Option<Prev>, BifCallError>` | Writes `key => val` (`K: Encode`, `V: Encode`, `Prev: for<'de> Decode<'de>`) into the caller's process dictionary with exact equality (`=:=`), returning `Ok(None)` if absent; requires `SandboxSurface::SupervisedActors` (otherwise `Eval(EvalError::Undef)` for `erlang:put/2`) |
| `extension::<T>(&self) -> Option<Arc<T>>` | Returns the VM's `T`, see [Use a value the VM holds](#use-a-value-the-vm-holds). `try_extension` also says why extensions are out of reach |
| `resource_owner(&self) -> &ResourceOwner` | Borrows the calling `Pid`'s `ResourceOwner` for `Resource::new_owned`; `on_owner_down` hooks fire when the calling `Pid` terminates (or on forced VM teardown), never when the reentrant BIF returns |

Same-PID apply runs through completion or exception on the caller's PID. It
shares the caller's mailbox, process dictionary, links, and monitors. Use
`ctx.call(dest, req, timeout)` for bounded cross-process RPC inside a reentrant
BIF. Rust code that holds a `Node` can use
`node.eval(module, function, args, timeout)` to run a separate BEAM process.

Decode a closure supplied by ordinary BEAM code as `OwnedTerm` and invoke it with
`cx.call_fun(&term, args)` inside a reentrant BIF. `Fun<Args, Out>` decodes
callbacks created by DREAM's native capture API and checks the arity when
`Args` has a fixed arity. Invoke a captured callback with
`cx.call_fun(&fun, args)` as well.

#### Error types, 3-tier return lowering, and OTP exception mapping

- **`BeamRaised`** (`dreamvm::bif::BeamRaised`): `{ pub class: ExceptionClass, pub reason: OwnedTerm, pub stacktrace: OwnedTerm }`. Implements `Display`, `std::error::Error`, and bidirectional `From<BeamException>`. Preserves the symbolic BEAM stacktrace verbatim for lossless rethrow.
- **`BifCallError`** (`dreamvm::bif::BifCallError`): compact (`<= 64 B`) error enum boxing large variants (`Raised(Box<BeamRaised>)`, `Eval(Box<EvalError>)`, `Call(Box<CallError>)`, `Send(Box<SendError>)`, `ResultDecode(Box<DecodeFailure>)`) alongside `Bif(BifErr)`, `Decode(DecodeError)`, `InvalidReply`, `Dispatch(String)`, and `Cancelled`. `std::error::Error::source()` unwraps the boxed inner errors directly (`&BeamRaised`, `&EvalError`, `&CallError`, `&SendError`, `&DecodeFailure`, `&DecodeError`). Implements `From` for `BeamRaised`, `BifErr`, `EncodeError`, `DecodeError`, `DecodeFailure`, `EvalError`, `CallError`, `SendError`, and `ImportError`.

Reentrant `#[bif(typed)]` return values use 3-tier autoref lowering:

1. **Tier 0 (`Result<T, BifCallError>`):** `Ok(val)` encodes `val` directly; `Err(err)` lowers to the OTP exception below.
2. **Tier 1 (`Result<T, E>` where `E: TypedBifRaiseError`, such as `BifErr` or `EncodeError`):** `Ok(val)` encodes `val` directly; `Err(err)` raises `error:<bif_err>` (attaching `error_info` when declared). Tier 1 takes precedence over Tier 2 even when `E` also implements `Encode`.
3. **Tier 2 (any `R: Encode`, including plain `T` or `Result<T, DomainErr>`):** encodes `R` as a normal BEAM term (`Result<T, DomainErr>` encodes as `{ok, T}` or `{error, DomainErr}` without raising).

| Rust outcome | BEAM exception raised in caller |
| --- | --- |
| `Err(BifCallError::Raised(r))` (or `Eval(EvalError::Raised { .. })`) | `r.class : r.reason` with `r.stacktrace` preserved verbatim (`error_info` omitted); if re-encoding or restoring the reason/stacktrace onto the caller's heap fails (for example under isolate quota exhaustion), a replacement error such as `error:system_limit` is raised instead |
| `Err(BifCallError::Bif(e))` or Tier-1 `TypedBifRaiseError` | `error:<e>` (`badarg`, `badarity`, `{badmap, []}`, `{badkey, []}`, `system_limit`, `badarith`); attaches `error_info` if set |
| `Err(BifCallError::Call(CallError::Timeout))` or `Eval(EvalError::Timeout)` | `exit:timeout` |
| `Err(BifCallError::Call(CallError::CallingSelf))` | `exit:calling_self` |
| `Err(BifCallError::Call(CallError::ServerDown(reason)))` | `exit:<reason>` |
| `Err(BifCallError::Eval(EvalError::Undef { .. }))` | `error:undef` (attaches `error_info` if set) |
| `Err(BifCallError::Call/Send/Eval(Encode(e)))` | `error:<e.into_bif_err()>` (attaches `error_info` if set) |
| `Err(BifCallError::Cancelled)` or `Call/Send/Eval(VmStopped)` | `exit:cancelled` |
| `Err(BifCallError::Decode(_))`, `ResultDecode(_)`, `InvalidReply`, `Dispatch(_)`, `Send(NotRegistered)`, or other `Call`/`Send`/`Eval` errors | `error:badarg` (attaches `error_info` if set) |
| Caught Rust panic (decode, poll, coroutine step, or worker body) | `error:{rust_panic, MsgBin}` (`MsgBin` truncated on a UTF-8 boundary to at most `4,096` bytes); VM stays alive |

#### Feature flags, admission limits, sandboxing, and shutdown

- **Cargo features:**
  - `beam-core` (included in `full`): enables `dreamvm::bif`, `BifAsyncCtx`, `BifThreadCtx`, `BeamRaised`, `BifCallError`, and reentrant `#[bif(typed)]` code generation without requiring Tokio.
  - `fiber` (included in `full`): enables `BifFiberCtx` and `schedule = "fiber"` at compile time; disabling `fiber` causes a compile-time error for `schedule = "fiber"` and `BifFiberCtx`.
  - `tokio` (included in `actors` and `full`, off in bare `beam-core`): optional. When active on the VM, `BifAsyncCtx` polls and `BifThreadCtx` workers automatically enter the VM's Tokio runtime handle so user code may also call Tokio I/O, while pure BEAM callbacks and `cx.sleep` work without Tokio.
- **Admission order and limits:**
  1. `SandboxPolicy` schedule gate (denied schedules raise `error:undef`).
  2. Scheduler availability gate (bare interpreter without a scheduler shard raises `error:notsup`; synchronous `ScriptSandbox` also rejects `schedule = "thread"` with `error:notsup` because OS threads wait outside the virtual clock).
  3. Cross-language nesting limit: `MAX_ACTIVATION_DEPTH = 64` active cross-language frames per process. Attempting a 65th nested activation raises `error:system_limit` before argument decoding runs.
  4. Non-blocking resource reservation before decoding:
     - `Thread`: attempts a non-blocking acquire on the bounded thread pool; a saturated pool raises `error:system_limit` immediately without blocking the scheduler.
     - `Fiber`: charges a persistent `1 MiB` (`DEFAULT_STACK_BYTES`) stack reservation against the active `IsolateMemoryQuota` in isolates (raising `error:system_limit` if over quota) and refunds it only after the coroutine stack unwinds.
  5. One-shot argument decode executes only after admission succeeds (inside `catch_unwind`), raising `error:badarg` on mismatch.
  6. Guard expressions (`when m:f(X)`) and `tracer_module` callbacks cannot invoke reentrant BIFs, and `VmIsolate::capture_boot_image` rejects actors with active cross-language stack frames.
- **`SandboxPolicy` opt-in:** below `SandboxSurface::TrustedNode`, both
  `SandboxPolicy::allow_reentrant_bifs` and
  `SandboxPolicy::allow_reentrant_thread_bifs` default to `false`. Enable
  `Async` and `Fiber` reentrant BIFs with
  `SandboxPolicy::with_allow_reentrant_bifs(true)` (or
  `ScriptSandboxBuilder::with_allow_reentrant_bifs(true)`). Enabling `Thread`
  reentrant BIFs requires both `allow_reentrant_bifs` and
  `allow_reentrant_thread_bifs` (`with_allow_reentrant_thread_bifs(true)`),
  making `allow_reentrant_bifs` the master switch.
- **Bounded drain shutdown:** `Vm::stop` runs supervisor and application
  shutdown before the core starts its single monotonic drain deadline, and both
  `Vm::stop` / `Vm::stop_blocking` and `VmIsolate::shutdown(timeout)` perform
  scheduler thread joins and resource cleanup outside that drain deadline. If
  the drain or worker-thread waits exceed the deadline, shutdown returns
  `ShutdownOutcome::TimedOut` or `VmIsolateShutdownOutcome::TimedOut` and
  detaches still-running worker threads cleanly; each detached worker releases
  its thread-pool permit only when the worker body and its Rust guards finish
  (before OS thread-local destructors run).

### Low-level term BIFs (`#[bif]`)

When a BIF inspects polymorphic terms directly, declare `arity` explicitly and
accept `&[BifVal<'call>]`:

```rust
use dreamvm::bif::{BifEnv, BifEnvDecode, BifErr, BifRet, BifVal, bif, bif_module};

bif_module!("native_math");

#[bif(arity = 2)]
fn add<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(left), Some(right)) = (args[0].as_small(), args[1].as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let sum = i128::from(left) + i128::from(right);
    match env.encode(&sum) {
        Ok(term) => BifRet::ok(term),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}
# fn main() {}
```

Once linked into the application, Erlang code calls `native_math:add(20, 22)`
and gets `42`; a non-integer argument raises `error:badarg`.

`name` defaults to the Rust function name. `bif_module!` supplies the BEAM
module name for declarations in its crate; `#[bif(module = "...")]` names it
per function instead. `capability = "..."` records introspection metadata (for
`dreamvm mcp` and surface catalogs) and does not block calls on an ordinary
`Vm`; runtime BIF restriction uses `SandboxSurface` and `BifVisibilityMask`
inside [`ScriptSandbox` and `VmIsolate`](sandbox.md).

Choose the leading context parameter by what the function needs:

| Parameter | Use it when |
| --- | --- |
| `&mut BifCtx<'call>` | The result is one of the arguments, or the function only inspects immediate values |
| `&mut BifEnv<'ctx, 'call, 'vm>` | The function needs the VM atom table, ETS, resources, persistent terms, codec helpers, or the caller's pid |

`BifVal<'call>` is valid only during this call. `BifVal::as_small` reads a
small integer and `BifVal::as_atom` reads an atom index resolved through
`env.atoms`. With `BifEnvDecode` in scope, `env.encode(&value)` writes any
[`Encode`](terms-and-codec.md) value onto the caller's heap
(`dreamvm::codec::raw::encode_to_bif_ctx(&value, env.ctx, env.atoms)` works when
holding split fields), and `env.decode::<T>(args[0])` decodes an argument into
any owned
[`Decode`](terms-and-codec.md) type. Return `BifRet::ok(term)`, or
`BifRet::err` with a `BifErr` (`BadArg`, `BadArity`, `BadMap`, `BadKey`,
`SystemLimit`, or `BadArith`). A panic is caught and raises `error:rust_panic`
in the caller while keeping the VM alive.

#### Look at a term without converting it

`env.decode::<T>` converts a whole argument to a Rust value. To branch on a
term's type, or to read one field of a large map, look at the term in place with
`env.view(val)`. It returns a `TermView` to match on:

```rust
use dreamvm::bif::{BifEnv, BifErr, BifRet, BifVal, TermView, bif};

/// `shapes:size(Term)` answers `{Kind, Size}`: the bytes of a binary, the
/// entries of a map, or the elements of a list.
#[bif(module = "shapes", arity = 1)]
fn size<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match measure(env, args[0]) {
        Ok(term) => BifRet::ok(term),
        Err(err) => BifRet::err(err),
    }
}

fn measure<'call>(
    env: &mut BifEnv<'_, 'call, '_>,
    term: BifVal<'call>,
) -> Result<BifVal<'call>, BifErr> {
    let (kind, size) = match env.view(term) {
        TermView::Bytes(bytes) => ("binary", bytes.len()),
        TermView::Map(map) => ("map", map.len()),
        TermView::List(list) => {
            let mut items = list.iter();
            let count = items.by_ref().count();
            // `[1 | 2]` has no length: what follows its last element is not `[]`.
            if !items.tail().is_nil() {
                return Err(BifErr::BadArg);
            }
            ("list", count)
        }
        _ => return Err(BifErr::BadArg),
    };
    let kind = env.intern_atom_val(kind)?;
    env.alloc_tuple_val(&[kind, BifVal::small(size as i64)])
}
# fn main() {}
```

`shapes:size(<<"abc">>)` returns `{binary,3}`. `shapes:size(42)` raises
`error:badarg`, and so does `shapes:size([1 | 2])`, as `length([1 | 2])` does.

| View | What it offers |
| --- | --- |
| `AtomView` | `is_str("ok")`, `as_bool()`, `to_atom()`, `resolve()` |
| `IntView` | `to_i64()` and `to_i128()` (`None` when the value does not fit), `to_bigint()`, `write_decimal(&mut string)` |
| `BytesView` | `get(index)` and `iter()` read any binary in place; `as_slice()` and `as_str()` copy only a binary of 64 bytes or fewer, one in a literal, or one that starts at a bit offset |
| `TupleView` | `get(index)` from zero, `iter()` |
| `ListView` | `iter()`, `uncons()`, `to_vec()` (`None` for an improper list) |
| `MapView` | `get(key)`, `get_atom("name")`, `try_for_each(...)`; keys compare with `=:=` |

A view borrows `env`, so finish with it before you build a term. The compiler
enforces this. The `BifVal`s you read out of a view stay valid until the
function returns.

These builders return `Err(BifErr::SystemLimit)` when the heap or the
[sandbox's memory quota](sandbox.md) has no room: `alloc_binary`,
`alloc_sub_binary`, `alloc_float`, `alloc_tuple_val`, `alloc_list_val` and
`alloc_map_from_pairs_val`. `intern_atom_val` does so when the atom table is
full. A value that can never be built is `Err(BifErr::BadArg)`: NaN, an infinity,
a range outside the binary, or an atom name over 255 characters.

`alloc_sub_binary` does not copy. The part shares the original's storage and
keeps all of it alive, so use `alloc_binary` for a small part you mean to keep.

#### Read and build maps with a fixed set of keys

When a function handles many maps with the same atom keys, such as rows or
structs, register the keys once as an `AtomMapSchema`. Every map built from it
shares one stored copy of the keys, and DREAM recognises such a map with a
single comparison:

```rust
use dreamvm::bif::{AtomMapSchema, BifEnv, BifErr, BifVal};
use dreamvm::prelude::*;

fn point_schema(env: &mut BifEnv<'_, '_, '_>) -> Result<AtomMapSchema, BifErr> {
    env.pin_atom_map_schema(&[atom("x"), atom("y")])
}

/// Swaps the coordinates of `#{x => X, y => Y}`.
fn swap<'call>(
    env: &mut BifEnv<'_, 'call, '_>,
    schema: &AtomMapSchema,
    point: BifVal<'call>,
) -> Result<BifVal<'call>, BifErr> {
    let mut values = [None; 2];
    env.extract_schema_values(point, schema, &mut values)?;
    let [Some(x), Some(y)] = values else {
        return Err(BifErr::BadArg);
    };
    env.alloc_map_with_schema_input_order(schema, &[y, x])
}
# fn main() {}
```

- `extract_schema_values` accepts any map whose keys are exactly the schema's,
  however it was built, and fills `values` in the order you listed the keys. It
  returns `Ok(false)` and leaves every value `None` when a key is missing or
  extra.
- `match_map_descriptor` and `MapView::values_for_descriptor` skip that search.
  They recognise only maps that share the schema's stored keys, and they return
  values in the VM's own order. `schema.slot(i)` is the position of the key you
  listed at `i`.
- A schema holds 1 to 32 distinct keys and belongs to the VM that made it.
  Another VM returns `Err(BifErr::BadArg)`.
- The VM keeps the keys until it stops, and keeps at most 512 KiB of them.
  Register schemas for key sets your program knows in advance, never for keys
  taken from input.
- `Node::pin_atom_map_schema` registers the keys from outside a native function,
  for example right after the VM starts.

#### Use a value the VM holds

A function that takes a `BifEnv` can read the VM's
[extensions](embedding.md#share-rust-values-inside-one-vm), such as a connection
pool, or the schema from the previous section:

```rust
use dreamvm::bif::{AtomMapSchema, BifEnv, BifErr, BifRet, BifVal, bif};
use dreamvm::prelude::*;

struct Point(AtomMapSchema);

/// `points:origin()` returns `#{x => 0, y => 0}`.
#[bif(module = "points", arity = 0)]
fn origin<'ctx, 'call, 'vm>(
    env: &mut BifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(point) = env.extension::<Point>() else {
        return BifRet::err(BifErr::BadArg);
    };
    let zero = BifVal::small(0);
    match env.alloc_map_with_schema_input_order(&point.0, &[zero, zero]) {
        Ok(map) => BifRet::ok(map),
        Err(err) => BifRet::err(err),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node();
    let schema = node.pin_atom_map_schema(&[atom("x"), atom("y")])?;
    node.insert_extension(Point(schema))?;
    // BEAM code can now call `points:origin()`.
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Functions that `dreamvm dev` reloaded cannot read extensions, because an edited
type can have another layout than the one the running program stored.
`extension` returns `None` there, and `try_extension` returns
`Err(ExtensionError::UnsupportedInDevReload)`.

#### Read the clock

`BifCtx` has `monotonic_ns`, `elapsed_monotonic_ns`, and `system_time_ns`, also
reached as `env.ctx.monotonic_ns()`. They agree with `erlang:monotonic_time/1`
and `erlang:system_time/1` in the same process, also in a simulation or a
sandbox with its own clock. `std::time::Instant` always reads the host clock.
`dreamvm::time` has the same three functions for Rust code without a context. On
a thread the VM does not run, they read the host clock.

When keeping an unchanged NIF wrapper module, pass the generated `*_BIF`
constants to `register_nif_interception`; the VM validates the exact function
set before the wrapper loads. See
[Build a mixed application](assembly.md#link-native-rust-crates).

### Keep normal scheduler calls bounded

Untyped `#[bif]` callbacks (taking `&mut BifCtx` or `&mut BifEnv`) and lexical
`#[bif(typed)]` callbacks run on the calling process's normal scheduler thread
and must not block, sleep, or wait for another process. Use
`#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]` with owned parameter
types for bounded off-scheduler function calls, a same-pid reentrant
`#[bif(typed)]` (`async fn`, `schedule = "fiber"`, or `schedule = "thread"`)
when Rust must call back into BEAM or wait on the caller's own `Pid`, and a
native process home when Rust should own its own mailbox or supervision
lifecycle. See [Process homes](process-homes.md) for the waiting and suspension
rules.

## Captured Rust closures (`Fun<Args, Out>`)

When application code passes a Rust closure directly to higher-order BEAM
functions such as `lists:map/2` or `Enum.filter/2`, `Node`, `AsyncCtx`, and
`ServiceContext` provide five closure constructors backed by `HDR_CLOSURE`
(`CLOSURE_FLAG_NATIVE_FUN`, without synthetic `.beam` wrapper modules, across
arities `0..=255`):

- `node.fun` / `cx.fun` / `node.fun_arity`: `Fn + Send + Sync + 'static` for
  concurrent and recursive calls across any number of processes;
- `node.fun_async`: async closure running on the invoking caller's exact `Pid`,
  preserving `self()`, the process dictionary, and Cranelift JIT eligibility on
  child `CallbackCtx::apply` and `apply_caught` calls across `.await` points;
- `node.fun_mut`: `FnMut + Send + 'static` (supporting `!Sync` captures) via a
  short custody swap without holding a `Mutex` across user code, raising
  `error:callback_busy` when called while its body is running (from any
  process; the caller never waits) and `error:callback_poisoned` after a
  panic;
- `node.fun_once`: `FnOnce + Send + 'static`, validating arity (`badarity`) and
  argument decoding (`badarg`) before claiming the body; on later calls the
  dispatcher still rejects a wrong arity with `badarity`, and a right-arity
  call raises `error:callback_consumed` before its arguments are decoded;
- `node.with_callback_scope`: safe `'scope`-borrowing closures that fence
  admission and drain in-flight calls before scope exit, raising
  `error:callback_closed` if escaped copies are called later. Each scoped
  closure runs one call at a time and raises `error:callback_busy` when called
  while its previous call runs.

Use `node.encode_term(&fun)` when building heterogeneous `OwnedTerm` argument
lists that carry live `Fun` or `Resource` handles, and `fun.control().close()`
to revoke a closure early. Closing drops the closure's captured state at once,
except for a scoped closure, whose captures are released shortly after on
another thread and at the latest when its scope exits.

## Inspectable state and resource owner-down hooks

Derive `#[derive(Inspect)]` (using `#[inspect(redact)]` on secret fields) on
service or resource state types so `dreamvm_native:get_state/1,2`,
`dreamvm_native:inspect_state/1,2`, and crash-frozen incidents render bounded
Erlang map diagnostics safely. `#[resource(on_owner_down = my_hook)]` registers
an owner-exit callback invoked inside `catch_unwind`; explicitly closed handles
return `ResourceError::AlreadyClosed`, and locks poisoned by a prior panic
return `ResourceError::Poisoned` rather than panicking callers.

## Option 2: Keep existing Rustler source

A Rustler 0.37.4 crate referenced by `[rust]` in `dreamvm.toml` builds against
DREAM's Rustler shim with its Rust source and BEAM `@on_load` wrapper unchanged.
Its declarations, load rules, codecs, resources, and limits are specified in:

- [Keep supported Rustler source](rustler-functions.md)
- [Keep Rustler resources](rustler-resources.md)
- [Use Serde values in a Rustler-compatible NIF](rustler-serde.md)

For differential verification of linked NIFs and full-stack applications against
OTP, see [Testing from BEAM](../../guides/testing-from-beam.md).

## Module discovery and adaptive reduction billing

`erlang:function_exported/3` observes linked `#[bif]` functions directly,
whereas `code:ensure_loaded/1`, `code:all_loaded/0`, module attributes, and
`module_info/0,1` are not synthesized automatically for bare linked functions.
When BEAM code relies on module-discovery metadata, list the module names under
`[rust] companion_modules` in `dreamvm.toml` so `dreamvm build` synthesizes
companion `.beam` discovery stubs, or ship an explicit companion `.beam` module.

DREAM's scheduler bills BIF reductions adaptively from measured execution time
and input sizes so runnable processes share scheduler slices fairly without
static cost declarations. Reaching the slice budget schedules preemption at the
return boundary; a Rustler function also honors explicit `consume_timeslice`
charges.

| Execution shape | Use it for |
| --- | --- |
| `#[bif(typed)]` / `#[bif]` | Short, bounded, non-blocking work finishing on the calling scheduler |
| `#[bif(typed, schedule = "dirty_cpu" \| "dirty_io")]` | Bounded CPU-heavy or blocking I/O work with owned arguments offloaded to the blocking pool |
| Reentrant `#[bif(typed)]` (`async fn`, `schedule = "fiber" \| "thread"`) | Same-pid BEAM callbacks, `$gen_call`, sleeps, process dictionary access, and `Pid`-owned resources without taking over the caller's mailbox |
| Rustler dirty NIF | Existing Rustler source whose bounded call must leave the scheduler thread |
| Native process or typed service | Waiting, long-lived state, mailboxes, backpressure, independent failure, or supervision |

See [Performance at the Rust and BEAM boundary](performance.md) for boundary
cost tradeoffs and [Failures, exits, and cancellation](lifecycle.md) for
exception and panic contracts.
