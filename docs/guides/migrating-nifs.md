# Migrating existing Rustler NIFs to DREAM

If you already have a Rust-backed Elixir library, you do not have to rewrite it
to run on DREAM. The compatibility shim builds your existing Rustler crate
against DREAM's runtime, leaving the Rust and Elixir source untouched.

This guide covers what the shim changes, how to verify the port against stock
BEAM, and when it is worth going further and writing DREAM-native code.

## Enabling the shim

The shim is per crate, set on the crate's entry in `dream.build.toml`:

```toml
[native]
crates = [
  { name = "my_nif", path = "native/my_nif", rustler_shim = true },
]
```

That injects a `[patch.crates-io]` into the generated manifest, redirecting the
crate's `rustler` dependency to DREAM's drop-in implementation. The patch has
to live in the generated manifest, so a hand-written `[patch]` in your own
crate is ignored — set the flag here.

## What stays the same

Your source does not change.

- **Rust** — `#[rustler::nif]` functions and `rustler::init!` stay exactly as
  written.
- **Elixir** — the wrapper module calling `load_nif/2` works unchanged,
  including its `@on_load` callback and its error-fallback bodies.

## What changes

The difference is in linking and loading, because DREAM builds one executable
rather than loading shared objects at runtime.

- **No `.so` or `.dll`.** DREAM does not dynamically load NIF libraries.
- **No `mix rustler` step.** The crate is compiled and linked directly into the
  assembled executable.
- **`load_nif/2` is intercepted.** Instead of searching the filesystem for a
  shared object, DREAM wires up the already-linked functions.

The last point is why the Elixir wrapper needs no edit: it still calls
`load_nif/2`, and the call still succeeds. Only what happens underneath is
different.

## Verify against stock BEAM

Because the source is unchanged, the same NIF can run on both runtimes — which
makes a direct comparison possible, and worth doing.

Keep a shared test corpus. Run it on stock BEAM with the original Rustler
`.so`, then on the DREAM executable with the shim, and compare. That comparison
is the only thing that actually establishes the port behaves identically; "it
compiled" does not.

The [ported-nif example](../../examples/ported-nif/) demonstrates the full
three-way version: stock BEAM with Rustler, DREAM with the shim, and a
DREAM-native port, all driven by one unchanged Elixir wrapper over a shared
corpus.

## When to go DREAM-native

The shim is the right long-term answer when your Rust source must also keep
building for standard Erlang/OTP. Rustler stays the portable surface; DREAM
just becomes another runtime it works on.

Port to DREAM-native `#[bif]` when:

1. You no longer need to support standard Erlang/OTP.
2. You need something the shim does not cover.
3. You want DREAM's ownership model, cancellation handling, or direct VM
   access.

[Rustler or DREAM-native?](rustler-vs-native.md) compares the two surfaces in
detail, and the
[compatibility report](../reference/rustler-compatibility-report.md) records
what the shim currently supports.

## Porting checklist

To move from the shim to a native port:

1. **Keep the Elixir wrapper.** Leave `@on_load` and `load_nif/2` in place; the
   fallback bodies keep working.
2. **Remove the shim.** Drop `rustler_shim = true` from the crate's entry.
3. **Depend on `dreamvm-native`** in the crate's `Cargo.toml`.
4. **Switch imports** to `use dreamvm_native::prelude::*;` and
   `dreamvm_native::bif`.
5. **Replace `#[rustler::nif]` with `#[bif]`**, naming the BEAM module with
   `bif_module!`.
6. **Replace `rustler::Term`** with DREAM's typed codec. Derive `Encode` and
   `Decode` on your own types in place of `NifMap` or `NifRecord`.
7. **Declare interception** with `register_nif_interception!`, so DREAM wires
   the BIFs up when the wrapper's `load_nif/2` runs. It names the package, the
   Elixir modules it answers for, the library name the wrapper loads, and the
   `*_BIF` constants each `#[bif]` generates:

   ```rust
   use dreamvm_native::bif::register_nif_interception;

   register_nif_interception! {
       package: "ported_nif",
       modules: ["Elixir.PortedNif.Native"],
       library: "libported_nif",
       functions: [CHECKSUM_BIF, SCALE_BIF, TAG_BIF],
   }
   ```

The [ported-nif example](../../examples/ported-nif/) has the complete
declaration.
8. **Run the corpus.** The hand-written port should match the stock Rustler
   oracle case for case, including the edge cases.

Step 8 is the one to do incrementally. Porting function by function against a
passing corpus keeps every step verifiable; porting the whole crate and then
testing turns one failure into a search.

## What to read next

- [Native functions](native-functions.md) — the `#[bif]` surface you would port
  to.
- [Ported NIF example](../../examples/ported-nif/) — all three paths side by
  side.
- [Application assembly](assembly.md) — where the crate entry lives.
