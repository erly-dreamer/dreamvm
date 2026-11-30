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
| Option 1: DREAM-native (`#[bif(typed)]`, `#[bif]`) | You own the Rust source and want DREAM's typed codec, scoped `BifEnv`, and dirty pool schedules | `dreamvm` |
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

When keeping an unchanged NIF wrapper module, pass the generated `*_BIF`
constants to `register_nif_interception`; the VM validates the exact function
set before the wrapper loads. See
[Build a mixed application](assembly.md#link-native-rust-crates).

### Keep normal scheduler calls bounded

Untyped `#[bif]` callbacks (taking `&mut BifCtx` or `&mut BifEnv`) run on the
calling process's normal scheduler thread and must not block, sleep, or wait
for another process. Use `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`
with owned parameter types for bounded off-scheduler function calls, an async or
thread process when work needs its own mailbox or lifecycle, and a fiber for
cooperative scheduler operations. See [Process homes](process-homes.md) for the
waiting and suspension rules.

## Captured Rust closures (`Fun<Args, Out>`)

When application code passes a Rust closure directly to higher-order BEAM
functions such as `lists:map/2` or `Enum.filter/2`, `Node`, `AsyncCtx`, and
`ServiceContext` provide five closure constructors backed by `HDR_CLOSURE`
(`CLOSURE_FLAG_NATIVE_FUN`, without synthetic `.beam` wrapper modules, across
arities `0..=255`):

- `node.fun` / `cx.fun` / `node.fun_arity`: `Fn + Send + Sync + 'static` for
  concurrent and recursive calls across any number of processes;
- `node.fun_async`: async closure running on the invoking caller's exact `Pid`
  via `SuspendedContinuation`, preserving `self()`, the process dictionary, and
  Cranelift JIT eligibility on child `CallbackCtx::apply` and `apply_caught`
  calls across `.await` points;
- `node.fun_mut`: `FnMut + Send + 'static` (supporting `!Sync` captures) via a
  short custody swap without holding a `Mutex` across user code, raising
  `error:callback_busy` when called while its body is running (from any
  process; the caller never waits) and `error:callback_poisoned` after a
  panic;
- `node.fun_once`: `FnOnce + Send + 'static`, validating arity (`badarity`) and
  argument decoding (`badarg`) before claiming the body and raising
  `error:callback_consumed` on subsequent calls;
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
| Rustler dirty NIF | Existing Rustler source whose bounded call must leave the scheduler thread |
| Native process or typed service | Waiting, long-lived state, mailboxes, backpressure, independent failure, or supervision |

See [Performance at the Rust and BEAM boundary](performance.md) for boundary
cost tradeoffs and [Failures, exits, and cancellation](lifecycle.md) for
exception and panic contracts.
