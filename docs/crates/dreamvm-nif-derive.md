# dreamvm-nif-derive

Layer: exempt (procedural macro; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-nif-derive` is the compile-time half of DREAM's typed Rust/BEAM
boundary. It generates the codec implementations, typed request bindings,
resource types, BEAM module imports, and application-environment accessors that
`dreamvm-nif` and `dreamvm-native` expose at runtime.

Nothing here executes in the VM. The crate produces tokens; the generated code
runs in the consumer.

Bounded decoder state has the derived type's visibility so public protocol
types expose a valid associated state through `Decode`. The generated state
stays hidden from the named application surface.

## Scope

Derive macros, each with a `Native*` twin:

- `Encode` / `Decode` / `DecodeRef` — the term codec for structs and enums,
  driven by the `#[term(...)]` attribute (`tuple`, `map`, `rename`,
  `byte_list`).
- `Inspect` — the `sys:get_state/1` view, with `#[inspect(redact)]`.
- `Request` — links a request type to its reply through `#[reply(T)]`.

Attribute macros:

- `resource` — an opaque, reference-counted handle to Rust state.
- `beam_module` — typed imports; generates the async, `_blocking`, and `_fiber`
  wrapper per `#[import]`.
- `app_env`: typed readers over the live OTP application environment. The
  runtime facade exports this macro only in the default owning-term
  composition; its generated code requires that facade's app-env module.

The `Native*` derives and the `native_*` attributes exist because a consumer
may depend on the `dreamvm-native` SDK facade or on the component crates
directly. Each macro resolves its generated runtime paths accordingly, and
preserves Cargo dependency renames.

## Out of scope

- **Runtime behaviour.** Codec semantics, error types, and the term
  representation belong to `dreamvm-nif` and `dreamvm-term`. This crate only
  emits calls into them.
- **The BIF surface.** `#[bif]` and `bif_module!` live in `dreamvm-bif-macro`
  (ADR 0003). The split is deliberate: the BIF macro is the BEAM-callable
  function surface, this crate is the value-conversion surface, and they have
  different consumers.
- **Rustler compatibility.** Rustler's derive names are
  `dreamvm-rustler-macros`.

## Runtime stance

None. A proc-macro crate has no layer because it has no runtime edges; it is
listed in `layer_excluded_crates` alongside the other macro crates.

## Verification

Compile-pass and compile-fail fixtures are the primary evidence: a derive is
correct when the generated code compiles and produces the expected term shape,
and helpful when a misuse fails with a message naming the fix.

```console
cargo test -p dreamvm-nif-derive
cargo test -p dreamvm-nif
RUSTDOCFLAGS="-D warnings" cargo doc -p dreamvm-nif-derive --no-deps
```

Round-trip behaviour is covered where the generated code runs, in
`dreamvm-nif`'s tests and the SDK consumer checks
(`cargo xtask check-sdk-consumer`), rather than duplicated here.

## Design evidence

- [ADR 0003](../decisions/0003-bif-macro-discipline.md) — why the BIF surface
  is a separate macro crate.
- [Terms and the Rust codec](../reference/rust-sdk/terms-and-codec.md) — the
  contract the derives implement.
- [`dreamvm-nif`](dreamvm-nif.md) — the runtime half.
