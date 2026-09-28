# dreamvm-bif-macro

Layer: exempt (compile-time macro crate; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-bif-macro` provides the `#[bif]` attribute used to expose Rust
functions as BEAM built-in functions. It generates argument conversion,
registry shims, cost callbacks, metadata, and inventory registration. The
function body still owns the BIF's behavior; the runtime dispatch table owns
reduction accounting and panic isolation.

This is a compile-time crate. Its generated code runs in the consumer crate.
Proc-macro crates sit outside the runtime layer graph under ADR 0001, and ADR
0003 makes `#[bif]` the canonical BIF declaration surface.

## Basic use

Application code normally imports the macro and its supporting types from the
`dreamvm-native` facade:

```rust
use dreamvm_native::bif::bif;

#[bif(module = "Elixir.Counter.Native", name = "add", arity = 2, cost = 1)]
fn add(left: u64, right: u64) -> u64 {
    left + right
}
```

The macro decodes the two BEAM arguments as `u64` values and encodes the return
value. A conversion failure raises `error:badarg` before `add` runs. Through
the application-facing `dreamvm-native` facade, the generated exception also
carries EEP-54 metadata for the public MFA, one-based argument position,
declared Rust parameter type, and codec explanation. Direct runtime-component
users keep their existing formatter path, and Rustler lowering keeps Rustler's
conversion semantics.

The module is supplied either at the site or once through `bif_module!`:

- `module = "..."`: BEAM module name.

The derivable attributes are optional overrides:

- `name = "..."`: defaults to the Rust function name.
- `arity = N`: derived from the signature and cross-checked when present.
- `cost = ...`: an integer, a `u32` constant path, or a quoted cost expression;
  defaults to one reduction.

The optional attributes select a different execution context:

- `wants_env = true`: prepend `&mut dyn EnvOps` for non-suspending process
  effects.
- `wants_process = true`: use the lower-level caller and process-table form.
- `schedule = "dirty_cpu"` or `schedule = "dirty_io"`: move blocking work to
  the dirty BIF path.
- `charge_owner = "descriptor" | "body" | "continuation" | "intercept"`:
  classify which component owns reduction charging for audit and calibration;
  defaults to `descriptor` and does not alter runtime accounting.
- `visibility = "private_nif"`: admit the body only for the declaring loaded
  module's local `nif_start` stub. Ordinary BIFs default to `public` and remain
  externally resolvable. Use the private form only when OTP names a helper in
  `-nifs` but omits it from the module exports.

`wants_env`, `wants_process`, and dirty scheduling are mutually exclusive.
The macro rejects incompatible combinations and parameter-count mismatches.

## Signature forms

### Synchronous BIFs

A normal synchronous BIF has one Rust parameter for each BEAM argument. Owned
parameters implement `Decode`; immutable borrowed parameters implement
`DecodeRef`. Common borrowed forms include `&str`, `&[u8]`, and the opaque
`TermRef<'_>` view for an argument whose application shape is intentionally
open. A derived borrowed view such as `Header<'_>` is also accepted directly;
qualified paths and renamed dependencies work the same way. These values are
valid only for the synchronous call; convert open data to `OwnedTerm` or fields
to their owned equivalents before retaining them or crossing a suspension
boundary.

The macro makes this choice before Rust resolves types. A visible non-`'static`
lifetime selects `DecodeRef`; an opaque type alias that hides the lifetime
cannot be inferred and should not be used in the boundary signature. Generic
paths without a visible lifetime, and explicit `'static` instantiations, remain
on `Decode`.

Successful returns may be an owned `Encode` value or
`Result<T, Exception>`. An omitted return type is Rust's unit value and encodes
as the empty BEAM tuple `{}`, matching Rustler. It is not the atom `nil` or
`:ok`. Borrowed returns are rejected because the value must outlive argument
decoding long enough to be encoded.

`Term` and `&Term` are deliberate raw escapes:

- `Term` clones the incoming term.
- `&Term` borrows the incoming term for the duration of the call.
- A `Term` return bypasses typed encoding.

Mutable borrowed arguments are rejected. Use an owned Rust value when the body
needs to mutate decoded data.

Under `term-heap-kernel-migration`, a converted stateless body instead uses
the selected lexical signature:

```text
for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>)
    -> NativeOutcome<'call>
```

Such a declaration writes `arity = N` explicitly because its Rust parameters
no longer repeat the BEAM arguments. The macro registers the selected shim and
its dynamic cost callback through `dreamvm-bif-traits`. An unconverted
stateless declaration emits only its legacy row, which the selected dependency
feature discards. It receives no selected registration, shim, dynamic-cost
callback, or adapter from `BifArgs` to an owning `Term` slice. Its legacy
`&[Term]` dynamic-cost adapter is inside the same selector boundary. Process
and environment registrations keep their distinct live-term cost adapters.
The macro's source census fixes the existing body categories so a new
unclassified signature cannot silently enter either pole.

An explicitly converted selected process BIF uses the internal lexical
kernel callback:

```text
for<'call, 'resident> fn(
    &Pid,
    &mut NativeCall<'call>,
    BifArgs<'call>,
    &mut ProcessBifContext<'resident>,
) -> NativeOutcome<'call>
```

The macro emits that MFA into the selected process inventory and emits no
legacy shadow row. Unconverted process and environment declarations retain
their existing registrations and authoring ABI. This callback is migration
kernel machinery, not the proposed permanent BIF-authoring surface. Broader
conversion waits for ordinary scoped projections and completion adapters to
establish a smaller authoring contract; it does not grow a continuation macro
around `NativeCall` and `BifArgs`.

Use `Bytes` for an owned BEAM binary and `ByteList` for a proper list of byte
integers. A direct `Vec<u8>` argument or return is rejected at macro expansion
so the signature cannot silently choose the list shape when the author meant a
binary. Other `Vec<T>` values remain ordinary proper lists. Because proc macros
run before type resolution, an opaque alias cannot be inspected; keep these
wire-shape types visible in the boundary signature.

### Environment-aware BIFs

An environment-aware BIF prepends `&mut dyn EnvOps` and then uses the same
typed argument and return rules:

```rust
#[bif(module = "jobs", name = "notify", arity = 2, cost = 1, wants_env = true)]
fn notify(env: &mut dyn EnvOps, destination: Term, message: Term)
    -> Result<bool, Exception>
{
    env.send(&destination, message)?;
    Ok(true)
}
```

`EnvOps` offers effects that complete without parking the calling process.
Blocking or resumable work belongs in a dirty BIF or another resumable runtime
API.

### Process-aware BIFs

`wants_process = true` is the lower-level runtime form. Its signature is:

```text
fn name(
    caller: &Pid,
    <arity BEAM arguments>,
    table: &mut ConcreteTable,
) -> R
```

The first and last parameters are context, not BEAM arguments. The table type
is copied from the function signature into the generated shim. The middle
arguments use the normal synchronous conversion rules.

Prefer `wants_env` for new code unless the operation specifically needs the
concrete process table or participates in existing low-level runtime plumbing.

### Dirty BIFs

A dirty BIF has one owned `Decode` parameter per BEAM argument and a trailing
`CancelToken`. Like a synchronous BIF, it may return an owned `Encode` value,
raw `Term`, or either form wrapped in `Result<_, Exception>`:

```text
fn name(<owned arguments>, cancel: CancelToken) -> Result<T, Exception>
```

Borrowed arguments, including `TermRef` and derived views with visible
lifetimes, are rejected because the body may cross a thread boundary. Use
`OwnedTerm` when the argument's application shape is open, or decode an owned
protocol type. Borrowed returns are rejected for the same reason. A typed
result is encoded on the blocking worker, then its term is detached before the
scheduler receives it. This preserves the owned buffer handoff and keeps VM
heap borrows out of the cross-thread path.
Under an attributed scheduler slot, the shim always returns
`NativeOutcome::Trap` before the body runs. A Tokio-backed scheduler uses
`spawn_blocking` for both multithreaded and current-thread runtimes. A scheduler
without a Tokio handle uses the VM's bounded four-worker fallback and 64-job
queue. Dropping either trap cancels the token. Saturation or failure to start
the fallback raises `error:system_limit` rather than creating another thread.

A direct shim call outside a scheduler slot remains synchronous because there
is no scheduler to retain and resume a trap. It receives a never-cancelled
token. This form is useful for focused unit tests, but does not weaken the
attributed scheduler contract.

The Rustler shim's generated lowering supplies the compatibility-only
`__dreamvm_authoring = "rustler"` marker. Hand-written DREAM-native code must
not use it; declare a plain `#[bif]` instead. When the marker is present,
generated code also brackets the Rustler callback with
`dreamvm_bif_traits::scheduler_thread`. An attributed normal environment shim
enters the marker around the Rustler inner call. A dirty shim enters it only in
the worker closure, never during a direct off-slot call. The marker therefore
matches Rustler's callback context without adding a flag to the scheduler loop
or changing DREAM-native `#[bif]` execution.

`dirty_cpu` and `dirty_io` currently use the same tracked worker mechanism.
Their different names do not select different executors today.

### Trapping and higher-order BIFs

A function returning `Result<NativeOutcome, Exception>` already supplies the
full return, exception, trap, or higher-order-call outcome. The macro forwards
that outcome through the registry shim.

## What the macro generates

For a function named `add`, the expansion introduces these items:

| Item | Purpose | Intended caller |
| --- | --- | --- |
| `add_inner` | Original body and signature, with its attributes preserved | Tests or shared BIF implementation code |
| `add_cost` | Computes cost from raw `&Term` arguments | Generated dispatch code |
| `add_cost_slice` | Adapts a dynamic cost to the registry callback shape | Any dynamic registration |
| `add_shim` | `NativeOutcome` registry adapter | Generated registry entry |
| `ADD_MODULE`, `ADD_NAME`, `ADD_ARITY` | Individual MFA fields | Runtime introspection |
| `ADD_BIF` | Typed MFA and declaring-crate descriptor | NIF interception declarations |
| `inventory::submit!` block | Adds the BIF to its dispatch inventory | Runtime table construction |

All generated implementation items are `#[doc(hidden)]`. The original
visibility is preserved on `_inner`; the dispatch entries are public because
the runtime links them across crate boundaries.

`_inner` is the useful entry when one BIF delegates to another in the same
crate. Calling `_shim` directly skips the dispatch table's reduction accounting
and panic isolation. `cargo xtask check-shim-callers` rejects direct shim calls
outside registry declarations and tests.

Inventory registration follows the active function form:

- nonselected normal and dirty BIFs submit the legacy `BifRegistration`;
- selected stateless BIFs submit the lexical
  `dreamvm-bif-traits::BifRegistration`;
- environment-aware BIFs submit `EnvBifRegistration`;
- process-aware BIFs submit `ProcessBifRegistration`.

The selected and legacy stateless rows are mutually exclusive at the
`dreamvm-bif-traits` dependency feature boundary. Converted MFAs therefore
have one executable callback authority. Selected dirty declarations emit a
compile error and no selected registration; their owned asynchronous pole is
a separate boundary.

The runtime builds its dispatch tables from those inventories. Process-aware
BIFs are not maintained in a separate hand-written registry.
`visibility = "private_nif"` is limited to the stateless registration form
because local `nif_start` interception dispatches through that table.

All three registration forms carry one executable `BifCostModel` and the same
cold `BifCostMetadata`. A literal, const path, or default becomes `Constant`; a
dynamic DSL declaration becomes `NativeCallback`, with its authored expression
stored beside the callback. The macro derives declaration provenance from
whether `cost` was written, preserves the source kind, derives scheduling class
from `schedule`, and records the selected charge owner and authoring surface.
Each registration also carries the declaring Cargo package and Rust module
path. Runtime dispatch evaluates the model and never consults the metadata.

The Rustler authoring marker has one runtime effect beyond metadata: it selects
the scheduler-context guard described above. The branch is resolved during
macro expansion, so ordinary DREAM-native shims contain no query, guard, or
thread-local access. Module-load callbacks are outside `#[bif]` lowering and
enter the same guard in the Rustler shim itself.

Every form also submits one `BifDeclaration` to a shared metadata inventory.
This does not participate in dispatch. It gives wrapper interception checks one
complete view across all three dispatch inventories and is the same value
exposed through the generated `*_BIF` constant.

## Conversion, failures, and reductions

The dispatch table computes and charges reduction cost from the raw BEAM terms
before invoking the typed shim. This has two consequences:

- malformed arguments still consume the declared call cost;
- `len(argN)` observes the original list or binary rather than a decoded Rust
  value.

After charging, a decode failure becomes `error:badarg`. A returned `Exception`
follows the same process exception path. A panic caught by the dispatch table
becomes `error:rust_panic`; the payload is not included in the exception
reason.

Registry shims do not themselves charge reductions. Their registry and
dispatch layer owns accounting around the full call. A dirty worker reports a
panic as `error:rust_panic`. The generated worker boundary marks that joined
panic as contained before the daemon panic hook runs, so it does not write a
fatal VM crash dump. An unmanaged-thread panic remains genuinely uncaught. A
direct off-slot dirty call invokes the body synchronously like an ordinary Rust
call.

The cost expression language accepts `len(argN)`, `+`, `-`, `*`, `/`, and
parentheses. Arguments are one-indexed. `len` counts binary bytes, tuple
elements, or map entries exactly. It counts at most 160,000 list cells so cost
evaluation cannot become an unbounded scheduler task, and returns one for other
terms. Addition, subtraction, and multiplication saturate at `u32::MAX`;
division by zero returns zero.

Every registration form carries a generated callback for dynamic costs. The
selected stateless callback reads the exact lexical `BifArgs` cohort. The
legacy, environment, and process callbacks read their live BEAM arguments
before decoding. The process-context dispatch path then applies the active
scheduler policy's multiplier. Flat costs use the same accounting path
without a callback.

## Facade and component consumers

An application crate should depend on `dreamvm-native`. If the expansion
cannot find a direct `dreamvm-bif-traits` dependency, it resolves
`dreamvm-native` with `proc-macro-crate` and rewrites generated runtime paths
through `dreamvm_native::__private`. Cargo dependency renames are supported.
This keeps the macro usable from a one-dependency application without exposing
DREAM's component graph in its manifest.

First-party component crates depend on `dreamvm-bif-traits` and the other
runtime components directly. Their expansions keep direct paths to
`dreamvm-term`, `dreamvm-error`, `dreamvm-nif`, `dreamvm-process`,
`dreamvm-resources`, `erly-symbols`, `inventory`, and `tokio` as needed.

The macro crate itself depends only on `syn`, `quote`, `proc-macro2`, and
`proc-macro-crate`. Runtime names appear only in generated token streams.

## Compile-time checks and syntax limits

The macro reports missing or unknown attributes, invalid attribute values,
arity mismatches, self receivers, invalid cost arguments, incompatible
execution forms, borrowed dirty arguments, mutable synchronous borrows, and
borrowed typed returns.

Proc macros run before Rust type resolution. This macro therefore recognizes
special return and raw-term forms by syntax:

- a path whose last segment is `Term` is treated as the raw term type;
- a path whose last segment is `Result` is treated as a fallible return;
- a first `Result` type argument ending in `NativeOutcome` selects the full
  outcome form.

Qualified paths work, but opaque type aliases cannot be resolved. Spell
`Result<T, Exception>` and `Term` directly in a BIF signature. A different
user-defined type named `Term` would also be mistaken for the raw escape.

Arity is checked at expansion time. Generated runtime entry points also use
`debug_assert_eq!` before indexing their argument slice; release builds trust
the dispatch table to call an entry with its registered arity.

## Verification

Run the focused macro suite while changing expansion behavior:

```bash
cargo test -p dreamvm-bif-macro
```

The suite includes:

- parser tests for the cost language;
- `trybuild` pass and fail cases for each signature form and diagnostic;
- runtime tests for owned, borrowed, `Term`, and `&Term` arguments, typed
  returns, `badarg`, and generated registration metadata;
- interpreter tests for dynamic environment and process BIF costs through the
  production registry path.

The external SDK and assembled native-extension checks cover facade rewriting
and a real BEAM caller:

```bash
cargo xtask check-sdk-consumer
cargo xtask check-native-extension
```

Follow the [working loop](../process/loop.md) for checkpoint and integration
validation. The workspace gate includes strict rustdoc, layer checks,
duplicate-MFA detection, registry coverage, shim-call enforcement, the public
surface inventory, and the external consumer suite.
