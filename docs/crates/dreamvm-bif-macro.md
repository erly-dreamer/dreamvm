# dreamvm-bif-macro

Layer: exempt (compile-time proc-macro crate; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-bif-macro` provides the `#[bif]` procedural attribute macro and `bif_module!`
helper used to register Rust functions as BEAM built-in functions in
`dreamvm-core-bif`'s `CoreBifRegistration` inventory. ADR 0003 selects `#[bif]`
as DREAM's canonical BIF authoring surface.

## Basic use

Direct `CoreBifRegistration` callbacks operate on `&mut BifCtx` (stateless) or
`&mut CoreBifEnv` (VM- and process-aware) with borrowed `BifVal` arguments and
return `BifRet`:

```rust
use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifErr, BifRet, BifVal};

#[bif(module = "Elixir.Example.Native", arity = 1)]
pub fn identity<'call>(
    _ctx: &mut BifCtx<'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    BifRet::ok(*val)
}
```

`module` accepts a string literal or constant path and defaults to
`crate::__BIF_MODULE`. `bif_module!("erlang");` binds that module constant for
a group or crate. `name` defaults to the Rust function name. `arity = N`
declares the BEAM arity. Static `cost = ...` attributes are rejected: live
execution calibrates `(base_cost, per_kb_cost)` automatically per registered
slot on `RealDriver`, while callbacks whose output or internal work exceeds
shallow input headers can add explicit deterministic reductions via
`BifCtx::charge_bytes`, `BifCtx::charge_items`, or `BifCtx::charge_work` (or
`CompatNativeCall::charge_extra_reductions`).

`capability = "..."` gates registration behind a VM construction-time
capability string. `visibility = "private_nif"` marks the entry private so it
resolves only from the declaring module's local NIF stub (`is_public: false`)
while remaining absent from public MFA lookup and `module_info(exports)`.

## Callback forms

The macro recognizes five Rust callback shapes and emits matching
`CoreBifRegistration` shims:

1. **Direct stateless (`&mut BifCtx`, `&[BifVal]`)**: sets `wants_process: false`
   and forwards `&mut env.ctx` to the authored body.
2. **Direct environment-aware (`&mut CoreBifEnv`, `&[BifVal]`)**: sets
   `wants_process: true` (or honors an explicit `wants_process` attribute) and
   forwards `&mut CoreBifEnv` directly so the callback can inspect atom tables,
   shared cold resources, or caller metadata.
3. **Compatibility stateless (`&mut CompatNativeCall`, `CompatBifArgs`)**: wraps
   `CoreBifEnv` in `dreamvm_core_bif::compat_v1_shim::CompatNativeCall` for
   zero-copy slice and builder helpers over `RegionOwner`.
4. **Compatibility process-aware (`&CompatPid`, `&mut CompatNativeCall`,
   `CompatBifArgs`, `&mut CompatProcessCtx`)**: supplies caller PID and
   process-level context over the same `CoreBifEnv` authority.
5. **Typed (`#[bif(..., typed)]`)**: infers BEAM arity automatically from the
   Rust parameter list (excluding an optional leading `&mut BifCtx` or
   `&mut CoreBifEnv` / `&mut BifEnv`), projects arguments via `TurnDecoder`
   without interning dynamic atoms, and encodes `T`, `Result<T, DomainErr>`,
   `Result<T, E: TypedBifRaiseError>`, or `BifRet<'call>` onto the caller's
   young heap. Adding `schedule = "dirty_cpu"` or `schedule = "dirty_io"` stages
   owned arguments through `SPACE_DETACHED` slabs onto the off-scheduler worker
   pool and rejects borrowed `&[u8]` or `&str` parameters at compile time.

No legacy owning-term slice, `EnvOps`, or dual-registry shim is emitted; every
form compiles to a single `CoreBifRegistration` entry.

## Generated items

For a callback named `identity`, expansion emits:

- `identity_inner`, preserving the authored body, visibility, and attributes;
- `identity_v2_shim` (or `identity_compat_v1_shim`), the `CoreBifRegistration`
  entry point;
- `IDENTITY_MODULE`, `IDENTITY_NAME`, and `IDENTITY_ARITY` constants; and
- an `inventory::submit! { CoreBifRegistration { ... } }` block.

Generated shims and constants carry `#[doc(hidden)]`. Direct calls to generated
`_shim` functions bypass interpreter reduction accounting and are guarded by
`cargo xtask check-shim-callers`.

## Path resolution and syntax

Proc macros inspect syntax before type resolution, so parameter types must end
in `BifCtx`, `CoreBifEnv`, `CompatNativeCall`, `CompatBifArgs`, `CompatPid`, or
`CompatProcessCtx` rather than opaque type aliases.

Generated paths resolve `dreamvm-core-bif` directly when the crate depends on it
(preserving Cargo package renames via `proc-macro-crate`), or route through
`dreamvm-native`'s hidden facade for external SDK consumers.

## Dependencies

- `syn`, `quote`, and `proc-macro2` parse attributes and generate token streams.
- `proc-macro-crate` resolves `dreamvm-core-bif` or `dreamvm-native` in the
  calling crate's `Cargo.toml`.

## Verification

Run unit and compile-fail (`trybuild`) suites with:

```bash
mise exec -- cargo nextest run -p dreamvm-bif-macro
```

The `tests/compile_pass/` and `tests/compile_fail/` fixtures verify stateless
and process-aware `BifCtx` and `CoreBifEnv` expansions, `bif_module!` scoping,
and rejection of invalid signatures or unsupported attributes (such as `cost`).
