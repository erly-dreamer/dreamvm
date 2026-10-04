# dreamvm-bif-macro

Layer: exempt (compile-time macro crate; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-bif-macro` exposes lexical Rust callbacks as BEAM built-in functions.
It emits registry shims, cost callbacks, MFA metadata, and inventory
registration. The callback owns its behavior; the runtime owns reduction
accounting and panic isolation. ADR 0003 selects `#[bif]` as the canonical BIF
surface.

## Basic use

Application code imports the macro and callback types from `dreamvm-native`:

```rust
use dreamvm_native::bif::{bif, BifArgs, NativeCall, NativeOutcome};

#[bif(module = "Elixir.Example.Native", arity = 1)]
fn identity<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_argument(args, 0).expect("declared argument exists")
}
```

The callback uses the current lexical argument and result arena. The Rust
signature describes this context, so `arity = N` must state the BEAM arity.
An owning `Term` slice, typed parameter list, or `EnvOps` callback is rejected;
there is no discarded legacy registration or conversion adapter.

`module` accepts a literal or constant path and defaults to
`crate::__BIF_MODULE`. `bif_module!` binds that module for a group or crate.
`name` defaults to the Rust function name. `cost` accepts an integer, a `u32`
constant path, or a quoted expression and defaults to one reduction.

`capability` gates a stateless registration by a construction-time capability.
`visibility = "private_nif"` limits either lexical body to the declaring loaded
module's local `nif_start` stub. Other registrations are public.
`charge_owner` records `descriptor`, `body`, `continuation`, or `intercept`
accounting ownership as cold metadata without changing dispatch behavior.

## Process callbacks and Rustler

Internal process producers use `wants_process = true` with this signature:

```text
for<'call, 'resident> fn(
    &Pid,
    &mut NativeCall<'call>,
    BifArgs<'call>,
    &mut ProcessBifContext<'resident>,
) -> NativeOutcome<'call>
```

These callbacks register in the existing selected process inventory.
Capability tags require the stateless form. Private NIF process callbacks use
the same process inventory and resident execution holder as public process
callbacks, while public MFA resolution and export discovery exclude them.

Generated Rustler process callbacks also carry the compatibility-only
`__dreamvm_authoring = "rustler"` marker. Only this form accepts
`dirty_cpu` or `dirty_io`: its lexical producer prepares an owned semantic
handoff, and the runtime admits, executes, and settles the worker callback.
The borrowed producer never crosses a worker boundary. The macro emits no
owning dirty closure, fallback executor, or alternate callback authority.
Hand-written DREAM-native declarations must not use the Rustler marker.

## Generated items

For a callback named `identity`, expansion emits:

- `identity_inner`, the original body and signature with attributes preserved;
- `identity_shim`, the lexical registry entry;
- `identity_selected_cost`, when the declared cost is dynamic;
- `IDENTITY_MODULE`, `IDENTITY_NAME`, `IDENTITY_ARITY`, and `IDENTITY_BIF`;
- executable inventory registration and a separate `BifDeclaration` row.

Implementation items are doc-hidden. The original visibility remains on
`_inner`; registry entry points are public for linkage. A shared BIF may call
another `_inner` implementation. Direct `_shim` calls bypass dispatch
accounting and panic isolation; `check-shim-callers` guards their consumers.
The metadata inventory supports wrapper interception and does not dispatch.

Stateless callbacks register through `dreamvm-bif-traits::BifRegistration`;
process callbacks register through
`dreamvm-process::SelectedProcessBifRegistration`. Both carry one executable
`BifCostModel` and the same cold declaration metadata. Runtime dispatch reads
the model, rather than consulting the metadata.

## Cost and failures

Dispatch charges the declared call cost before invoking the lexical body.
`len(argN)` observes the original BEAM argument. It counts binary bytes,
tuple elements, and map entries exactly, bounds list traversal, and returns
one for other values. Arithmetic saturates; division by zero returns zero.
The dynamic callback receives the same lexical `BifArgs` cohort as dispatch.

The body returns `NativeOutcome` directly, including return, exception,
yield, and runtime-purpose outcomes. It selects argument validation and
exception construction explicitly. The macro does not infer typed codecs,
encode return values, or generate EEP-54 conversion errors.

## Facade and syntax

If the consumer names `dreamvm-bif-traits` directly, generated paths keep
component names. Otherwise `proc-macro-crate` resolves `dreamvm-native` or
the Rustler shim and rewrites paths through its hidden facade. Cargo
dependency renames are preserved.

Proc macros inspect syntax before type resolution. Callback context and
outcome types must use paths ending in `NativeCall`, `BifArgs`,
`NativeOutcome`, and, for process callbacks, `Pid` and `ProcessBifContext`.
Opaque aliases cannot be inferred. Rust type checking validates the generated
call and registered function pointer. Generated entry points debug-assert
argument arity; release dispatch supplies the registered cohort.

## Verification and current closeout

Use the focused library suite for parser and expansion changes:

```bash
cargo test -p dreamvm-bif-macro --lib --no-fail-fast
```

The compile fixtures exercise lexical stateless and resident signatures,
module stamping, dependency paths, and invalid declarations. Cost metadata
checks preserve authored provenance and accounting owners. Rustler's real
scheduler fixture consumers cover native worker outcomes, resources, and
cancellation. External SDK and assembled extension consumers prove facade
rewriting and real BEAM entry. Follow the working loop for the integrated gate
and final preflight.

The generated Rustler process registration carries its source-free callback,
schedule, and arity in the same canonical declaration as the lexical shim.
The internal callback option requires Rustler authoring provenance and a
process-aware declaration; it creates no additional registry or invocation
authority.
