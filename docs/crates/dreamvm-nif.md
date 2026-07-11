# dreamvm-nif

Status: ready (NIF-2 -- full scalar matrix + zero-copy borrowing set + `#[derive]` container macros + real-VM dogfood). Sibling proc-macro crate: `dreamvm-nif-derive`.
Milestone: v0.7 NIF-2 (the typed conversion layer)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`); `dreamvm-nif-derive` is a proc-macro crate, layer-exempt.

## What this crate is

The typed conversion layer of the native (NIF) boundary: the two
traits a native-code author uses to move values across the
Rust<->`Term` seam, plus the reference impls for the scalar and
zero-copy borrowing set, plus (Phase B) the `#[derive(FromTerm,
IntoTerm)]` container macros.

- [`FromTerm<'a>`] -- decode a Rust value out of a borrowed `Term`.
- [`IntoTerm`] -- encode a Rust value into a `Term`.

`dreamvm-nif` is the seed of the long-term **public NIF-author
surface** (the prelude a re-authored NIF or a v0.8 interop shim
`use`s). NIF-2 populates it with the conversion layer; later chunks
grow it (Resource re-exports, the author prelude). It is deliberately
NOT `dreamvm-bif-traits`: see "Why its own crate" below.

## The two design facts that shape the whole crate

Both were established by reading the substrate, not assumed. They are
the reason the crate is small, low, and dependency-light.

### 1. Both directions are `Env`-free

- **Decode** (`FromTerm`) reads a `Term` that already exists in the
  VM (some bytecode built it; the loader tabled its atoms). It
  produces Rust values by inspecting that term and, for the borrowing
  set, aliasing its backing storage. It allocates nothing, mutates no
  process state, and needs no privileged verb. So `FromTerm` takes a
  plain `&'a Term`, not an `Env`.
- **Encode** (`IntoTerm`) builds terms through the **ambient
  per-slot thread-local arena** -- `Term::tuple` / `cons` / `binary`
  / `int` / `atom` take no heap argument (the same ambient-allocation
  contract the `Env` facade documents: there is deliberately no
  `heap()` method). So `IntoTerm` is `fn into_term(self) -> Term`
  with no `Env` / heap parameter. The one runtime precondition is
  that it runs on a scheduler-slot thread (arena initialised) -- true
  for every BIF/NIF body and for the `dreamvm-test` `Vm::headless`
  facade.

Consequence: the conversion traits do not name `Env`, `BifProcess`,
`ProcessTable`, or anything in the process/sched tier. They sit at
the foundation, above `dreamvm-term` only.

### 2. Decode is atom-table-free (the atom-safety invariant, satisfied by construction)

The CRITICAL INVARIANT of NIF-2 is: *the conversion layer never
creates atoms from decoded input -- lookup-only; an unknown atom
decodes to badarg, so untrusted input cannot grow the atom table.*

In DREAM this invariant is not merely honoured, it is **structurally
impossible to violate in the base design**, because of how atom
identity works:

- `erly_symbols::Atom` is an `Arc<str>` with **content-based**
  equality (ADR 0004). The `dreamvm-atom-table` 24-bit index is a
  dispatch accelerator, NOT identity: two atoms are equal iff their
  strings are equal, tabled or not. `Term::atom(Atom::known("foo"))`
  produces an **untabled** atom (index 0) whose identity is the
  string `"foo"`.
- Therefore an atom-typed decode (a `bool`, an enum tag, a struct
  map-key match) compares atoms **by string content** --
  `term.as_atom()?.atom().as_str() == "false"`, or equivalently a
  content-based `AtomIndex` `PartialEq` against a precomputed untabled
  field atom. This touches neither the atom table nor any interner. An
  unknown incoming atom simply matches nothing and the decode returns
  a `TermError` (-> `badarg`). No string derived from input is ever
  passed to `intern` or to `Atom::from_utf8`-then-table-insert.
- **Rule for any future extension** that genuinely needs a
  name->index resolution (none in the base design): use
  `AtomTable::by_name` (lookup-only, `None` on miss), **never**
  `intern`. But the base scalar+borrow+derive set needs no atom-table
  handle at all -- it is a stronger result than "lookup-only": it is
  "no lookup."
- **Encode** freely constructs atoms from FIRST-PARTY names (field /
  variant identifiers known at compile time) via `Atom::known` /
  `Term::atom`. These are untabled, bounded by the type definition
  (not by input), and are the expected, safe direction.

## Trait signatures

```rust
/// Decode a Rust value out of a borrowed `Term`.
///
/// `'a` is the term's borrow. A borrowing impl (`&'a [u8]` / `&'a str`)
/// aliases the term's byte backing with zero copy; an owned impl ignores
/// the lifetime. Decode is pure: it reads the term, allocates nothing
/// (borrows) or only the owned value (owned impls), and never grows the
/// atom table.
pub trait FromTerm<'a>: Sized {
    fn from_term(term: &'a Term) -> Result<Self, TermError>;
}

/// Encode a Rust value into a `Term` through the ambient per-slot arena.
///
/// No heap / `Env` argument: `Term::tuple` / `cons` / `binary` / ... use
/// the thread-local arena of the executing scheduler slot.
pub trait IntoTerm {
    fn into_term(self) -> Term;
}
```

### The decode error

```rust
/// Why a `FromTerm` decode failed. Rich + testable so a decode test can
/// assert on the shape; folds to `error:badarg` at the BIF boundary.
#[non_exhaustive] // NOT added pre-1.0 -- see ADR 0007; shown here for intent
pub enum TermError {
    WrongType { expected: &'static str }, // term was not the expected shape
    IntRange  { target: &'static str },   // integer out of the target width
    Utf8,                                  // binary was not valid UTF-8
    MissingKey { key: &'static str },      // struct field absent from the map (derive)
    UnknownVariant,                        // enum tag matched no variant (derive)
    NonAtomKey,                            // struct map had a non-atom key (derive)
}

impl From<TermError> for dreamvm_error::Exception {
    fn from(_e: TermError) -> Self {
        dreamvm_error::Exception::badarg_no_interner()
    }
}
```

Rationale for a dedicated `TermError` rather than returning
`dreamvm_error::Exception` directly: it keeps decode testable without
constructing VM exceptions and gives a NIF author a useful reason,
while the `From` glue lets a BIF body write `let n =
i64::from_term(&args[0])?;` and have `?` flow into the macro's
`NativeOutcome::Except(badarg)` fold with no ceremony.
(`badarg_no_interner` builds the `error:badarg` value with untabled
atoms -- no interner, so the whole decode path stays interner-free.)
`#[non_exhaustive]` is shown for intent only; per ADR 0007 the API
hardening sweep is a 1.0 task -- do NOT add the attribute pre-1.0.

## The scalar set

Reference impls committed in Phase A are marked `[ref]`; the rest are
mechanical fill-in for Phase B.

| Rust type            | decode (`FromTerm`)                            | encode (`IntoTerm`)              |
|----------------------|------------------------------------------------|----------------------------------|
| `i64` `[ref]`        | `as_int()`                                     | `Term::int`                      |
| `i8/i16/i32/isize`   | `as_int()` + `try_from` range-check            | `Term::int`                      |
| `u8/u16/u32/usize`   | `as_int()` + `try_from` range-check            | `Term::int`                      |
| `u32` `[ref]`        | `as_int()` + `u32::try_from`                   | `Term::int(self as i64)`         |
| `u64`                | `as_int()` (>=0) or `as_bigint()`              | `Term::bigint` (may exceed i64)  |
| `bool` `[ref]`       | atom `true`/`false` (string compare)           | `Term::atom(true/false)`         |
| `f64` `[ref]`        | `as_float()`                                   | `Term::float`                    |
| `f32`                | `as_float()` (narrowing, documented lossy)     | `Term::float(self as f64)`       |

Decode of a fixed-width integer **rejects out-of-range values with
`TermError::IntRange`** (BEAM-faithful: a C NIF's `enif_get_int`
returns false on overflow). `i128`/`u128` and the bignum-carrying
integer decode are a documented Phase-B/follow-on (route through
`as_bigint`).

## The borrowing / zero-copy set

The headline of the layer: decoding a binary argument into a Rust
byte-view costs **zero allocations**.

| Rust type   | decode                                             | allocations |
|-------------|----------------------------------------------------|-------------|
| `&'a [u8]`  | `term.as_binary()` (byte-aligned binary/sub-binary)| **0**       |
| `&'a str`   | `as_binary()` + `str::from_utf8` (validate)        | **0**       |
| `Vec<u8>`   | `as_binary()`.`to_vec()`                            | 1 (copy)    |
| `String`    | `as_binary()` + validate + `to_owned`              | 1 (copy)    |

- The borrow aliases the `Term`'s byte backing (`ReprView::Binary`
  -> `&[u8]`, or a byte-aligned `BitBinary` sub-slice). The `'a` in
  `FromTerm<'a>` is exactly this borrow's lifetime.
- A sub-byte (non-byte-aligned) bitstring or a non-binary term is
  `TermError::WrongType`.
- Scope note: the borrowing set targets **binaries** (the
  NIF-idiomatic byte carrier), not Erlang strings (lists of
  codepoints). A list-of-int "string" decode is a separate owned impl
  (follow-on), because it must allocate to flatten the list.

Gate B2/B3 (`crates/dreamvm-nif/tests/alloc_borrow.rs`) asserts the
zero-copy property **directly via pointer identity**: the decoded slice
must alias the source term's own byte backing (same `as_ptr()`, same
len), and the owned `Vec<u8>` counterpart must NOT. The workspace forbids
`unsafe` (`unsafe_code = "forbid"`, ADR 0009), which rules out a
hand-rolled counting global allocator; pointer identity is the stronger
safe proof anyway (zero allocations is necessary-but-not-sufficient for
zero-copy, whereas aliasing the source is exactly the guarantee).

## Resource handles (v0.7 NIF-3)

The conversion layer extends to opaque resource handles:

- `impl<'a, T: ResourceState> FromTerm<'a> for Resource<T>` -- decode a typed
  `Resource<T>` out of a resource term (`enif_get_resource` analog). Fails
  `WrongType` if the term is not a resource, or if its backing type is not
  `Resource<T>` for this `T`. The returned handle shares the term's allocation.
- `impl<T: ResourceState> IntoTerm for Resource<T>` -- encode a handle into an
  opaque resource term (`enif_make_resource` analog).

The downcast mechanism lives in `dreamvm-resources`
(`Resource::from_resource_ref` -> `ResourceRef::clone_any_arc` upcast +
`Arc::downcast`); this crate holds only the trait glue. That is why
`dreamvm-nif` gains a same-layer dependency on `dreamvm-resources` (acyclic:
`dreamvm-resources` does not depend back). `dreamvm-nif` is the public NIF-author
prelude, so it re-exports the resource surface (`Resource`, `ResourceRef`,
`NifResource`, `OnOwnerDown`, `resource_info_all/one`, and the `#[resource]`
attribute) -- an author writes `use dreamvm_nif::{Resource, resource,
OnOwnerDown};`. The `#[resource]` macro emits `::dreamvm_resources::` paths (a
resource author depends on `dreamvm-resources`, the resource home); see
`docs/crates/dreamvm-resources.md` for the lifecycle/owner-down/counting design.

## The derive layer (Phase B spec)

`#[derive(FromTerm, IntoTerm)]` on structs and enums.

### Structs -- default map-shaped

```rust
#[derive(FromTerm, IntoTerm)]
struct Point { x: i64, y: i64 }
// encode: #{x => X, y => Y}     (keys are untabled atoms from field names)
// decode: read map; for each field, find the key atom by CONTENT compare
//         (never intern); missing key -> TermError::MissingKey;
//         value decoded via <FieldTy as FromTerm>.
```

- Key atoms are precomputed once per field as untabled `AtomIndex`
  and compared via the content-based `PartialEq` -- the atom-safety
  invariant holds by construction (no intern, no by_name needed).
- Extra map keys are ignored (forward-compatible decode), documented.
- Container overrides: `#[term(tuple)]` -> positional tuple
  `{X, Y}`; `#[term(record = "point")]` -> tagged record tuple
  `{point, X, Y}` (Erlang record shape).

### Enums -- default tagged-tuple

```rust
#[derive(FromTerm, IntoTerm)]
enum Msg { Ping, Pong(i64), Data { len: u32 } }
// Ping        -> atom `ping`
// Pong(N)     -> {pong, N}
// Data{len}   -> {data, #{len => Len}}   (struct-variant payload = map)
// decode: read the tag atom by CONTENT compare; unknown tag ->
//         TermError::UnknownVariant (THE atom-safety point: an unknown
//         incoming tag interns nothing, it just fails to match).
```

- Unit variant -> bare atom; tuple variant -> `{tag, f0, f1, ...}`;
  struct variant -> `{tag, #{..}}` (override `#[term(tuple)]` for
  positional payload).

### Field/container attributes (v0.7 minimal set)

- `#[term(rename = "erl_name")]` -- field key / variant tag override.
- `#[term(default)]` -- missing map key -> `Default::default()`
  instead of `MissingKey`.
- container `#[term(tuple)]` / `#[term(record = "..")]` / `#[term(map)]`.

Everything else (`with`/`as` adapters, flatten, borrowed derive
fields) is documented follow-on, not v0.7.

## Layer + dependency placement

- **Layer 5** (`layer_map`), alongside `dreamvm-error`,
  `dreamvm-bif-traits`, `dreamvm-etf`. Dependencies, all downward /
  same-layer:
  - `dreamvm-term` (L4) -- `Term` + the ambient constructors + the
    `as_*` decoders.
  - `dreamvm-error` (L5, same-layer DAG) -- `Exception` for the
    `From<TermError>` boundary glue.
  - `erly-symbols` -- `Atom` for encode-side atom construction.
- It does **not** depend on `dreamvm-bif-traits`. The reverse edge is
  the acyclic one: `dreamvm-bif-traits` (or the `#[bif]` macro) MAY
  later depend up onto `dreamvm-nif` to auto-convert BIF arguments.
  Keeping the conversion traits BELOW `bif-traits` preserves that
  option without a cycle.
- The **derive** proc-macro lives in the sibling crate
  `dreamvm-nif-derive` (proc-macro crates cannot export non-macro
  items; added to `layer_excluded_crates` exactly like
  `dreamvm-bif-macro`), re-exported through `dreamvm-nif` behind a
  `derive` feature (on by default; the serde pattern) so authors write
  `use dreamvm_nif::FromTerm; #[derive(FromTerm)]`.

## `dreamvm-nif-derive` (the macro arm)

Per ADR 0005, the proc-macro sibling's scope is recorded here (it is
the macro arm of this one public surface, the way `dreamvm-bif-macro`
relates to the BIF crates -- one surface, two crates).

- **What it is**: `#[derive(FromTerm, IntoTerm)]` plus (v0.7 NIF-3) the
  `#[resource]` attribute macro. The derives emit impls that call the
  `dreamvm_nif::__private` runtime helpers, so a consumer needs only
  `dreamvm-nif`. `#[resource]` (NIF-3) generates the `NifResource` counting
  impl + a `ResourceTypeInfo` inventory submission for `dreamvm:resource_info`;
  it emits `::dreamvm_resources::` paths (a resource author depends on
  `dreamvm-resources`), does not touch the type, and does not generate the
  owner-down hook (`OnOwnerDown` is a separate hand-written impl -- the serde
  split, since one impl cannot be half macro-generated and half hand-written).
- **Why its own crate, not `dreamvm-bif-macro`**: `#[bif]` is an
  *attribute* macro for the internal BIF surface; `#[derive(FromTerm)]`
  is a *derive* for the public NIF-author surface -- different audiences,
  kept separate (simplicity: do not fold unrelated macro surfaces). It
  also avoids merge contention: parallel NIF lanes edit
  `dreamvm-bif-macro/lib.rs`, and a new derive crate never touches it.
- **Expansion shape**:
  - struct (named, default) -> `map(vec![(atom("field"), field.into_term()), ..])`
    for encode; `map_field(term, "field")?` per field for decode
    (`map_field_or_default` under `#[term(default)]`).
  - struct `#[term(tuple)]` -> positional `tuple(..)`; `#[term(record="n")]`
    -> `{n, f0, ..}` with a decode-side tag check.
  - tuple struct -> positional tuple by default.
  - enum (default) -> unit variant = bare `atom(tag)`; tuple variant =
    `{tag, f0, ..}`; struct variant = `{tag, #{..}}` (map payload), or
    `{tag, f0, ..}` under variant `#[term(tuple)]`. Decode dispatches on
    the tag atom by **content compare** (`tag_name` / `tuple_tag`);
    unknown tag -> `UnknownVariant`.
  - variant tags default to `snake_case(Ident)` (`Ping`->`ping`,
    `DataFrame`->`data_frame`); struct field keys are the field ident
    verbatim (already snake). `#[term(rename="..")]` overrides either.
- **v0.7 limits (documented follow-on)**: borrowing derive fields (a
  struct with a `&'a str` field) and generic containers needing
  synthesized `T: FromTerm` bounds are out of the v0.7 minimal set; the
  generated `FromTerm` impl threads a fresh `'__t` decode lifetime and
  the type's own generics but does not synthesize per-field bounds.

## Why its own crate (not folded into `dreamvm-bif-traits`)

- The conversion traits are `Env`-free and process-tier-free (fact 1
  above); folding them into `dreamvm-bif-traits` would couple the
  **public author conversion surface** to the internal
  `BifProcess`/`ProcessTable`/`Ctx`-GAT machinery and wrongly imply
  `Env` is on the conversion path.
- `dreamvm-nif` is the intended long-term public prelude home; the
  conversion layer is its natural first tenant. `dreamvm-bif-traits`
  stays the private "traits the `#[bif]` macro emits against" crate it
  says it is.
- Simplicity discipline: no premature second crate for the traits
  themselves (one crate holds both `FromTerm` and `IntoTerm` and all
  scalar/borrow impls); the only split is the unavoidable proc-macro
  sibling.

## Dogfood / test plan

- **Unit** (`crates/dreamvm-nif/tests/conversions.rs`): the full integer
  matrix including the bignum band (`i64::MAX`/`MIN`, `u64::MAX` decode),
  scalar/atom/borrow round-trips, and every derive shape (map/tuple/record
  struct, tagged-tuple enum, `default`/`rename`, unknown-variant errors).
- **Zero-copy** (`crates/dreamvm-nif/tests/alloc_borrow.rs`): pointer
  identity, per B2/B3 above.
- **Real round-trip** (`crates/dreamvm-test/tests/nif_convert.rs`) via
  the merged `Vm::headless` facade + the committed
  `nif_convert_fixture.beam`: encode -> `echo/1` -> decode; decode a
  VM-built map (`make_point/2`) with the derive; and hand a
  derive-encoded map to Erlang (`sum_point/1`) so the map SHAPE is
  Erlang-verified (ADR 0008 real-fixture discipline; the facade is
  reused, never re-implemented).

## Resolved at the Phase A review

1. **Derive crate home**: new `dreamvm-nif-derive` sibling (see the
   section above). Also avoids merge contention with lanes editing
   `dreamvm-bif-macro`.
2. **Error type**: dedicated `TermError` + `From<TermError> for
   Exception -> badarg_no_interner()`.
3. **Struct-variant enum payload default**: map-shaped (`{tag, #{..}}`)
   mirroring the struct default; variant `#[term(tuple)]` opts into
   positional.
