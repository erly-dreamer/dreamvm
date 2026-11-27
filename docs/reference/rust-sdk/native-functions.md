# Write Rust functions that BEAM code can call

`#[bif]` and the Rustler shim let BEAM code call Rust functions linked into
the application executable. The call runs inside the calling BEAM process, on
its scheduler thread, and returns a term or raises an exception there. Use
DREAM-native for new DREAM-specific code. Choose Rustler compatibility when
keeping the source runnable on standard Erlang/OTP is a concrete requirement.

A DREAM-native callback is synchronous: it reads its arguments, writes its
result onto the caller's heap, and returns. It cannot wait for another process
or keep a borrow of the caller's heap after it returns. Work that needs a
mailbox, a wait, or its own lifetime belongs in a native process.

| Door | Start here when | Rust dependency |
| --- | --- | --- |
| DREAM-native | You control the Rust source and want DREAM's scoped call context and explicit process APIs | `dreamvm` |
| Rustler compatibility | A high-level Rustler 0.37.4 crate must keep the same source on standard Erlang/OTP and stays within DREAM's supported shim subset | `rustler`, patched during `dreamvm build` |

The assembly model links native crates into the application executable; DREAM
does not dynamically load their `.so`.

If you have not written native Rust for DREAM before, start with
[Call Rust from BEAM code](../../guides/calling-rust-from-beam.md): it covers the
function-versus-process choice, how Rust reaches the running system, and what
BEAM callers see, before this page's authoring detail.

If you are deciding between the doors rather than implementing one already,
start with [Migrating NIFs](../../guides/migrating-nifs.md) for the
one-minute rule, runtime guarantees, trust boundary, and migration steps.

## Current examples and evidence

[Embedded rules](../../../examples/embedded-rules/) links a `#[bif]` fee
helper into a standalone executable whose loaded Erlang module calls it.

The [Rustler NIF oracle](../../../acceptance/rustler_oracle/) uses the same Elixir
wrapper and Rustler source for stock OTP and an assembled DREAM executable.
Build it through the ordinary application workflow, then compare its value,
resource-lifecycle, and custom-tracer probes with stock OTP:

```bash
cargo run -p dreamvm-cli -- build --manifest acceptance/rustler_oracle/dream.toml
cargo xtask check-rustler-oracle --dream-executable acceptance/rustler_oracle/dreamvm
```

This oracle's manifest uses pinned host Mix to compile its BEAM modules.
The comparison executes those modules and their linked callbacks on the
assembled DREAM runtime. The command without `--dream-executable` checks only
the stock oracle. The external linked-Rustler consumer loads a committed BEAM
wrapper through
the public VM builder and checks normal callbacks, exceptions, dirty CPU and
I/O resource calls, repeated-load rejection, and independent VM activation.
Selected `dreamvm-nif` tests cover typed resource encoding and decoding, and
`dreamvm-test` runs a real BEAM resource echo fixture to check exact owner
identity. See the
[Rust boundary evidence](acceptance.md#rust-boundary-evidence) for the active
integration scope.

Existing Rustler resources can keep their normal- and dirty-call `ResourceArc`
allocation, owned and borrowed arguments, and opaque BEAM handles. Start with
[Using Rustler resources](rustler-resources.md) for the smallest complete
example, ownership model, dirty scheduling guidance, and current callback
limits.

Existing Serde models can use Rustler's feature-gated `SerdeTerm<T>` wrapper or
the fallible `rustler::serde::{from_term, to_term}` functions. See
[Using Serde in a Rustler-compatible NIF](rustler-serde.md) for the term
shapes, borrowed-value lifetime, atom policy, and dirty-call boundary.

## Door A: write a DREAM-native function

A native crate depends on `dreamvm`. DREAM calls a runtime-implemented
BEAM function a BIF, or built-in function. This one adds two integers:

```rust
use dreamvm::bif::{BifEnvDecode, BifErr, BifRet, BifVal, CoreBifEnv, bif, bif_module};

bif_module!("native_math");

#[bif(arity = 2)]
fn add<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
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

Once the crate is linked into the application, Erlang code calls it as
`native_math:add(20, 22)` and gets `42`. A non-integer argument raises
`error:badarg`, as a BEAM BIF does.

Declare `arity` explicitly. It counts BEAM arguments: the Rust callback takes
the call context and an argument slice instead of one parameter per BEAM
argument, and BEAM itself caps arity at 255. `name` defaults to the Rust
function name. `bif_module!` supplies the
BEAM module name for the declarations in its crate; `#[bif(module = "...")]`
names it per function instead. `capability = "..."` records introspection
metadata (for `dreamvm mcp` and surface catalogs) and does **not** block calls
on an ordinary `Vm`; runtime BIF restriction uses `SandboxSurface` and
`BifVisibilityMask` inside [`ScriptSandbox` and `SandboxedIsolate`](sandbox.md).

Choose the first parameter by what the function needs:

| Parameter | Use it when |
| --- | --- |
| `&mut BifCtx<'call>` | The result is one of the arguments, or the function only inspects them |
| `&mut BifEnv<'ctx, 'call, 'vm>` (`CoreBifEnv`) | The function needs the VM: the atom table, ETS, resources, persistent terms, or the caller's pid |

A `BifVal<'call>` is a term handle valid only during this call.
`BifVal::as_small` reads a small integer and `BifVal::as_atom` an atom's index;
`env.atoms` resolves that index to its name. With `BifEnvDecode` in scope,
`env.encode(&value)` writes any [`Encode`](terms-and-codec.md) value onto the
caller's heap (`encode_to_bif_ctx(&value, env.ctx, env.atoms)` is also available
when holding split fields), and `env.decode::<T>(args[0])` decodes an argument
into any owned
[`Decode`](terms-and-codec.md) type, such as a nested tuple or a derived struct,
and returns a `DecodeError` for the wrong shape. Return
`BifRet::ok(term)`, or `BifRet::err` with a `BifErr` to raise `badarg`,
`badarity`, `badmap`, `badkey`, `system_limit`, or `badarith` in the caller.
Return a `BifErr` for every invalid input. A panic is contained: it raises
`error:rust_panic` in the caller and the VM keeps running, but it is a bug in
the callback, not an error path.

Link registrations through the application's native crate manifest. When
keeping an existing NIF wrapper, declare its exact generated `*_BIF` function
set with `register_nif_interception!`; the VM validates the module and native
crate owner. See [Building a mixed
application](assembly.md#link-native-rust-crates) for crate entries.

### Write a typed BIF with `#[bif(typed)]`

When a BIF has fixed argument and return types rather than polymorphic `BifVal`
inspection, add `typed` to `#[bif(...)]`. DREAM infers the BEAM arity from the
Rust parameter list (excluding an optional leading `&mut BifCtx` or
`&mut CoreBifEnv`), decodes arguments directly via `TurnDecoder` without
interning dynamic atoms, and encodes the return value onto the caller's heap:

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

### Keep synchronous work bounded

Untyped `#[bif]` callbacks (taking `&mut BifCtx` or `&mut CoreBifEnv`) run on
the calling process's normal scheduler thread only and must not block, sleep, or
wait for another process. Use `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`
with owned parameter types for bounded off-scheduler function calls, an async or
thread process when work needs its own mailbox or lifecycle, and a fiber for
cooperative scheduler operations. See [Environment and suspension](env-and-suspend.md)
for these boundaries.

## Captured Rust Funs (`Fun<Args, Out>`)

When application code wants to pass a Rust closure directly to higher-order
BEAM functions such as `lists:map/2` or `Enum.filter/2` without defining a
module or process protocol, `Node`, `AsyncCtx`, and `ServiceContext` provide
five explicit closure constructors backed by `HDR_CLOSURE`
(`CLOSURE_FLAG_NATIVE_FUN`, zero synthetic `.beam` wrapper modules, full
`0..=255` arity):

- `node.fun` / `cx.fun` / `node.fun_arity`: `Fn + Send + Sync + 'static` for
  concurrent and recursive calls across any number of processes;
- `node.fun_async`: async closure running on the invoking caller's exact `Pid`
  via `SuspendedContinuation`, preserving `self()`, the process dictionary, and
  Cranelift JIT eligibility on child `CallbackCtx::apply` and `apply_caught`
  calls across `.await` points;
- `node.fun_mut`: `FnMut + Send + 'static` (supporting `!Sync` captures) via a
  short custody swap without holding a `Mutex` across user code, raising
  `error:callback_busy` on recursion and `error:callback_poisoned` after a
  panic;
- `node.fun_once`: `FnOnce + Send + 'static`, validating arity (`badarity`) and
  argument decoding (`badarg`) before claiming the body and raising
  `error:callback_consumed` on subsequent calls;
- `node.with_callback_scope`: safe `'scope`-borrowing closures that fence
  admission and drain in-flight calls before scope exit, raising
  `error:callback_closed` if escaped copies are called later.

Use `node.encode_term(&fun)` when building heterogeneous `OwnedTerm` argument
lists that carry live `Fun` or `Resource` handles, and `fun.control().close()`
to revoke a closure early.

## Inspectable state and resource owner-down hooks

Derive `#[derive(Inspect)]` (using `#[inspect(redact)]` on secret fields) on
service or resource state types so `dreamvm_native:get_state/1,2`,
`dreamvm_native:inspect_state/1,2`, and crash-frozen incidents render bounded
Erlang map diagnostics safely. `#[resource(on_owner_down = my_hook)]` registers
an owner-exit callback invoked inside `catch_unwind`; explicitly closed handles
return `ResourceError::AlreadyClosed`, and locks poisoned by a prior panic
return `ResourceError::Poisoned` rather than panicking callers.

## Door B: keep supported Rustler source

Rustler calls a native function a NIF. A Rustler 0.37.4 crate discovered by
`dream.toml` (`[rust]`) builds against DREAM's Rustler
shim with its source and BEAM wrapper unchanged. Its declarations, load rules,
codecs, resources, and limits are covered in
[Keep supported Rustler source](rustler-functions.md),
[Using Rustler resources](rustler-resources.md), and
[Using Serde in a Rustler-compatible NIF](rustler-serde.md).

## Understand what BEAM is calling

A NIF is a native function exposed through the Erlang NIF convention. A BIF is
a function implemented by the runtime. DREAM's `#[bif]` is the common linked
registration surface: DREAM-native authors use it directly, while the Rustler
shim lowers supported `#[rustler::nif]` declarations to it. BEAM callers still
see an ordinary module, function, and arity.

The call belongs to the calling BEAM process. A normal function body runs on
that process's scheduler thread and does not gain a new pid, mailbox, failure
boundary, or supervision policy. That is why a native call fits short work but
is not a substitute for a stateful service.

### Module discovery vs. `erlang:function_exported/3`

`erlang:function_exported/3` observes linked `#[bif]` functions directly,
whereas `code:ensure_loaded/1`, `code:all_loaded/0`, module attributes, and
`module_info/0,1` are **not** synthesized automatically for bare linked
functions. When BEAM code relies on module-discovery metadata, list the module
names under `[rust] companion_modules` in `dream.toml` (so `dreamvm build`
synthesizes companion `.beam` discovery stubs) or ship an explicit companion
`.beam` module (as `dreamvm-liveview` does for Phoenix closures).

## Account for reductions and keep normal work bounded

Reductions are the scheduler's cooperative work budget. DREAM's scheduler
accounts for BIF work adaptively from measured execution time and input sizes so
other runnable processes get fair opportunities to run without hand-tuned static
cost guesses. Reaching the reduction budget schedules preemption at the return
boundary rather than stopping a Rust function in the middle of its body; a
Rustler function also honors any explicit `consume_timeslice` charge its body
makes.

Choose the execution shape from the work:

| Shape | Use it for |
| --- | --- |
| `#[bif]` / `#[bif(typed)]` | Short, bounded, non-blocking work that finishes on the calling scheduler |
| `#[bif(typed, schedule = "dirty_cpu" \| "dirty_io")]` | Bounded CPU-heavy or blocking I/O work with owned arguments offloaded to the blocking pool |
| Rustler dirty NIF | Existing Rustler source whose bounded call must leave the scheduler thread |
| Native process or typed service | Waiting, blocking, long-lived work, owned state, a mailbox, backpressure, a separate failure lifecycle, or supervision |

Do not block a scheduler thread while waiting for another process, a condition
variable, or I/O. For a long-lived async operation, use a native process. [Performance at the Rust and
BEAM boundary](performance.md) explains the measurement and scheduling
tradeoffs; [Failures and cancellation](lifecycle.md) covers the observable
failure contracts.
