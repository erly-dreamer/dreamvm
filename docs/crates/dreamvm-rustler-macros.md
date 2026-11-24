# dreamvm-rustler-macros

Layer: exempt (procedural macro; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-rustler-macros` is the compile-time half of DREAM's Rustler
compatibility shim. It provides Rustler's macro names, emitting ordinary DREAM
constructs underneath, so an unmodified Rustler crate compiles against DREAM
when its Cargo dependency is patched to point at the shim.

The whole crate exists to preserve one property: **the user's source does not
change.** Every design choice here follows from that.

## Scope

- `#[nif]` — rewrites a Rustler NIF into a DREAM `#[bif]`, including the
  `schedule = "DirtyCpu" | "DirtyIo"` option.
- `init!` — binds the BEAM module once at the crate root, standing in for
  Rustler's registration.
- `#[resource_impl]` — Rustler's resource registration shape.
- The product and enum derives: `NifMap`, `NifTuple`, `NifRecord`,
  `NifStruct`, `NifException`, `NifUnitEnum`, `NifTaggedEnum`,
  `NifUntaggedEnum` — each generating ordinary `Encoder` and `Decoder`
  implementations over DREAM's codec.

Names, attribute spellings, and generated term shapes follow Rustler's, not
DREAM's. Where the two disagree, Rustler wins here — a shim that is more
principled than the thing it shims is a shim that does not work.

## Out of scope

- **The runtime surface.** `rustler::Env`, `Term`, `Binary`, `ResourceArc`, and
  the rest live in `dreamvm-rustler-shim`. This crate only generates calls into
  them.
- **DREAM-native authoring.** New code that only targets DREAM should use
  `#[bif]` and the `dreamvm-nif-derive` codecs, which expose DREAM's ownership
  and cancellation model directly. See
  [Rustler or DREAM-native?](../guides/rustler-vs-native.md).
- **Extending Rustler.** A macro here tracks upstream Rustler's surface at the
  pinned version. Adding a DREAM-only capability under a Rustler name would
  break the one-source property.

## Runtime stance

None. A proc-macro crate has no runtime edges and is listed in
`layer_excluded_crates`.

## Verification

The binding evidence is differential, not unit-level: the same unchanged
Rustler source must behave identically on stock BEAM and on DREAM. The
[ported-nif example](../../examples/ported-nif/) runs one Elixir wrapper over a
shared corpus against three legs — stock BEAM with a real `.so`, DREAM through
this shim, and a hand-written DREAM-native port — and requires byte-identical
results.

```console
cargo test -p rustler
cargo test -p rustler --features serde
just ported-nif
```

Supported surface is tracked in the
[Rustler compatibility report](../reference/rustler-compatibility-report.md)
and the shim ledger, which `dreamvm inspect rustler-compatibility` reads.

## Design evidence

- [ADR 0025](../decisions/0025-rust-native-nif-boundary.md) — the native NIF
  boundary this shim sits inside.
- [`dreamvm-rustler-shim`](dreamvm-rustler-shim.md) — the runtime half.
- [Migrating Rustler NIFs](../guides/migrating-nifs.md) — the user-facing path.

The NIF expansion emits a `CoreBifRegistration` shim routing normal-scheduler
calls into `dreamvm-rustler-shim`'s direct-word `NifCallCtx` and dirty-scheduler
calls onto the persistent worker pool. Loaded-generation admission remains
runtime authority; merely reading registration metadata cannot activate a NIF.
