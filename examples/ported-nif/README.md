# Port a Rustler NIF to DREAM

This example runs one Elixir NIF wrapper three ways from a single shared corpus
(binaries, signed lists, UTF-8 strings, unit and non-empty tuples, integers):

1. **Stock BEAM** loads a small Rustler `.so` -- the reference oracle.
2. **A hand-written DREAM port** keeps the same wrapper and dispatches its
   functions to `#[bif]` Rust code linked into the application executable.
3. **The UNMODIFIED Rustler crate, built on DREAM** -- the same
   `native/rustler/src/lib.rs` the oracle compiled, byte-for-byte, linked into a
   DREAM executable through the `rustler` drop-in shim. This is the headline:
   the *same* Rustler source runs on stock BEAM and on DREAM, so a team can run
   their suite against DREAM while keeping BEAM in production.

All three produce byte-identical corpus ETF.

Start with these files:

- [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex) is the unchanged
  Elixir wrapper. It has an `@on_load` callback, calls `load_nif/2`, and keeps
  the usual `nif_error/1` fallback bodies.
- [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs) is the reference NIF
  loaded by stock BEAM -- and, unchanged, the source DREAM builds through the
  shim (path 3).
- [`native/dream/src/lib.rs`](native/dream/src/lib.rs) is the hand-written port
  (path 2). Its interception declaration acknowledges the wrapper's `load_nif/2`
  call, and its `#[bif]` functions provide the implementation.
- [`lib/ported_nif.ex`](lib/ported_nif.ex) owns the inputs and expected results
  used by every runtime.
- [`dream.build.toml`](dream.build.toml) assembles the hand-written port;
  [`dream.build.rustler.toml`](dream.build.rustler.toml) assembles the
  unmodified Rustler crate (`rustler_shim = true` injects the shim `[patch]`).

From the DREAM repository root, run:

```console
just ported-nif
```

The check builds and runs the Rustler library with the pinned OTP and Elixir
toolchain, records its corpus, removes the shared library, then assembles two
DREAM executables (the hand-written port and the unmodified Rustler crate
through the shim), copies each alone to a clean directory, and runs the same
corpus. The check finishes with:

```text
check-ported-nif: ok
```

## Translate the Rust code

The common Rustler concepts have direct DREAM counterparts:

| Rustler | DREAM |
| --- | --- |
| `#[rustler::nif]` | `#[bif(module = ..., name = ..., arity = ..., cost = ...)]` |
| `Binary<'_>` | `&[u8]` for a borrowed binary, or `Bytes` for an owned binary |
| `Encoder` and `Decoder` | `Encode`, `Decode`, and `DecodeRef` |
| `NifResult<T>` | `Result<T, Exception>` |
| `ResourceArc<T>` and `Resource` | `Resource<T>` and `#[resource]` |
| `schedule = "Normal"`, `"DirtyCpu"`, or `"DirtyIo"` | normal execution, or `schedule = "dirty_cpu"` / `"dirty_io"` plus a trailing `CancelToken`; repeated options use the final value |
| `rustler::init!` | `#[bif]` registrations plus `register_nif_interception!` |

The Elixir module and function names stay the same. Each DREAM `#[bif]` names
the wrapper's module, function, and arity. The interception declaration names
the library basename passed to `load_nif/2` and lists the generated `*_BIF`
constants. Those constants avoid repeating the MFA details. DREAM checks that
the list is the exact native surface for the declared wrapper modules before it
loads application code. `dreamvm build` then links the native crate and
packages the Mix application into one executable.

## Differences that need a design change

DREAM does not load a Rustler `.so` or implement the C `erl_nif` ABI. The port
is compiled into the application executable, so dynamic native-plugin loading
is not available.

Rustler's process-independent `OwnedEnv` and arbitrary-thread `enif_send`
patterns do not have an API-compatible replacement. Model long-lived or
callback-driven work as a DREAM native process and communicate through its
mailbox instead. A call-scoped `EnvOps` context remains available for short,
non-suspending VM effects.

Dirty work is cooperatively cancelled. A `dirty_cpu` or `dirty_io` function
receives a `CancelToken` and must check it at bounded intervals. Return an
explicit `Exception` for failures callers should handle; do not rely on panic
text matching between runtimes.
