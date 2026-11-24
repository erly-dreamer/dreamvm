# dreamvm-nif-derive

Layer: exempt (procedural macro; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-nif-derive` is the compile-time half of DREAM's typed Rust/BEAM
boundary. It generates the codec implementations, typed request bindings,
resource types and BEAM module imports that
`dreamvm-nif` and `dreamvm-native` expose at runtime.

Nothing here executes in the VM. The crate produces tokens; the generated code
runs in the consumer.

Encode and Decode emit the canonical destination-neutral codec directly over
`TermSink` and `TurnDecoder`. Generated code has no owning-term branch,
intermediate recipe staging, or runtime selector. Borrowed `DecodeRef`, raw
`Inspect` rendering, inline imports, and application-environment accessors are
absent because their runtime APIs are absent. Service state inspection uses the
current owned-value hook on the service itself.

Derived map structs and default `{tag, map}` named enum variants resolve known
atom keys through `O(1)` `CachedAtomKey` slots without interning untrusted atoms,
build small maps (`<= 32` fields) on a fixed stack `[(RawWord::NIL, RawWord::NIL); N]`
array without heap `Vec` allocation, and cache flat-map key offsets through
`FlatMapFieldCache` with automatic `HAMT` fallback.
Field renames, missing optional fields, `#[term(default)]` fallbacks, and
ignored unknown keys share one generated field reader. Tuple tag and arity
validation runs directly against `TurnRead` before decoding positional payloads.
`#[beam_module]` packs immediate call arguments inline via `ImportArgPack` and
stages compound call arguments into one shared `SPACE_DETACHED` slab.

## Enum codec identifier hygiene

Generated enum `Encode` and `Decode` implementations keep every internal
identifier disjoint from user variant and field names by construction. Variant
atom caches and payload bindings are indexed by declaration position (such as
`__VARIANT_TAG_0`, `__field_0`, `__v_field_0`, and `__map_field_0`) rather than
interpolating raw source variant or field identifiers into generated local or
type names. Source identifiers select only the application's own constructors
and checked wire names, so protocol variants named `Start`, `Init`, `Done`,
`TupleTag`, `Terminal`, or `Variant0` compile and round-trip without colliding
with generated codec machinery.

## Scope

Derive macros, each with a `Native*` twin:

- `Encode` / `Decode` - the term codec for structs and enums,
  driven by the `#[term(...)]` attribute (`tuple`, `map`, `rename`,
  `byte_list`).
- `Request` - links a request type to its reply through `#[reply(T)]`.
- `Resource` / `Service` - compute deterministic 64-bit compile-time
  `LAYOUT_HASH` values over type path, size, alignment, and field names, types,
  and byte offsets, and emit `DevResourceLayoutInfo` / `DevServiceLayoutInfo`
  registrations for `dreamvm dev` state survival (ADR 0066).

Attribute macros:

- `resource` - an opaque, reference-counted handle to Rust state, including
  compile-time `NifResource::LAYOUT_HASH` and `DevResourceLayoutInfo`.
- `beam_module` - typed imports; generates explicit caller-honest `eval::`
  (isolated process with timeout on `Node`), `apply::` (same-pid async call on
  `AsyncCtx`, `CallbackCtx`, or `SerializedServiceContext`), and `fiber::`
  (same-pid coroutine call on `Fiber`) submodules alongside top-level isolated
  and `#[import(process)]` wrappers, supports `-> Result<Out, DomainErr>`
  (`{ok, Out} | {error, DomainErr}` mapped to `ImportError<DomainErr>::Domain`
  versus `ResultDecode(DecodeFailure)`), and emits `BeamModuleImportDeclaration`
  records to `inventory` for boot-time export verification.


The `Native*` derives and the `native_*` attributes exist because a consumer
may depend on the `dreamvm-native` SDK facade or on the component crates
directly. Each macro resolves its generated runtime paths accordingly, and
preserves Cargo dependency renames.

## Out of scope

- **Runtime behaviour.** Codec semantics, error types, and the term
  representation belong to `dreamvm-nif`, `dreamvm-core-word`, and
  `dreamvm-core-heap`. This crate only emits calls into them.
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
