# Port a Rustler NIF to DREAM

This example runs one Elixir NIF wrapper in two places. Stock BEAM loads a
small Rustler library. DREAM keeps the same wrapper and dispatches its functions
to Rust code linked into the application executable. A shared corpus checks
binaries, signed lists, UTF-8 strings, unit and non-empty tuples, and integers
on both paths.

The DREAM crate depends only on `dreamvm-native`. Start with these files:

- [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex) is the unchanged
  Elixir wrapper. It has an `@on_load` callback, calls `load_nif/2`, and keeps
  the usual `nif_error/1` fallback bodies.
- [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs) is the reference NIF
  loaded by stock BEAM.
- [`native/dream/src/lib.rs`](native/dream/src/lib.rs) is the port. Its
  interception declaration acknowledges the wrapper's `load_nif/2` call, and
  its `#[bif]` functions provide the implementation.
- [`lib/ported_nif.ex`](lib/ported_nif.ex) owns the inputs and expected results
  used by both runtimes.

From the DREAM repository root, run:

```console
just ported-nif
```

The check builds and runs the Rustler library with the pinned OTP and Elixir
toolchain. It then removes that shared library, assembles a DREAM executable,
copies only the executable to a clean directory, and runs the same corpus. The
check finishes with:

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
| `schedule = "DirtyCpu"` | `schedule = "dirty_cpu"` plus a trailing `CancelToken` |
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
